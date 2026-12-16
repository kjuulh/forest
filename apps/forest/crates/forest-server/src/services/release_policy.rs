use chrono::Utc;
use forest_policy::Plan;
use mire::EventStore;
use uuid::Uuid;

use crate::domains::release_policy::{ReleasePolicy, ReleasePolicyEvent};

pub(crate) const MERGE_AUTO_APPROVAL_KEY: &str = "forest_merge_auto_approval";
pub(crate) const MERGE_AUTO_APPROVAL_REASON: &str = "auto-approved by policy: no destroys/replaces";
const SAFE_MERGE_POLICY: &str = "no-destroys-replaces";

/// Called while the coordinator holds the intent lock, which also fences
/// supersession. Unavailable evidence leaves the existing manual gate in place.
pub(crate) async fn may_auto_approve_merge(
    state: &crate::State,
    intent_id: Uuid,
    stage_id: &str,
) -> bool {
    match merge_plans_are_safe(state, intent_id, stage_id).await {
        Ok(safe) => safe,
        Err(_) => {
            tracing::warn!(%intent_id, stage_id, "could not verify merge plan; manual approval required");
            false
        }
    }
}

async fn merge_plans_are_safe(
    state: &crate::State,
    intent_id: Uuid,
    stage_id: &str,
) -> anyhow::Result<bool> {
    use crate::destinations::{
        terraform_plans::TerraformPlanStore, terraformv1::saved_plans_digest,
    };

    let releases = forest_persistence::repositories::release_intents::merge_approval_candidates(
        &state.db,
        intent_id,
        stage_id,
        MERGE_AUTO_APPROVAL_KEY,
        SAFE_MERGE_POLICY,
    )
    .await?;
    if releases.is_empty() || releases.iter().any(|(_, _, enabled)| !enabled) {
        return Ok(false);
    }

    let plans = TerraformPlanStore::new(state.db.clone());
    let policies = ReleasePolicies::new(state.event_store.clone());
    for (release_id, destination_id, _) in releases {
        let saved = plans.load(intent_id, destination_id).await?;
        if saved.is_empty() {
            return Ok(false);
        }
        let plan = policies
            .plan(release_id, &saved_plans_digest(&saved))
            .await?;
        if !plan.as_ref().is_some_and(merge_plan_is_safe) {
            return Ok(false);
        }
    }
    Ok(true)
}

fn merge_plan_is_safe(plan: &Plan) -> bool {
    plan.summary.delete == 0
        && plan.summary.replace == 0
        && plan.summary.other == 0
        && !plan.has_destroy
        && plan.changes.iter().all(|change| {
            matches!(change.actions.as_slice(), [action] if action == "create" || action == "update")
        })
}

#[cfg(test)]
mod merge_approval_tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn only_known_non_destructive_merge_plans_qualify() {
        for (actions, expected) in [
            (vec!["no-op"], true),
            (vec!["read"], true),
            (vec!["create"], true),
            (vec!["update"], true),
            (vec!["delete"], false),
            (vec!["delete", "create"], false),
            (vec!["create", "delete"], false),
            (vec!["forget"], false),
            (vec!["create", "forget"], false),
        ] {
            let plan = forest_policy::reduce(&json!({
                "resource_changes": [{"change": {"actions": actions}}]
            }))
            .unwrap();
            assert_eq!(merge_plan_is_safe(&plan), expected, "{actions:?}");
        }
        assert!(merge_plan_is_safe(
            &forest_policy::reduce(&json!({})).unwrap()
        ));
    }
}

#[derive(Clone)]
pub struct ReleasePolicies {
    events: EventStore,
}

impl ReleasePolicies {
    pub fn new(events: EventStore) -> Self {
        Self { events }
    }

    pub async fn record_plan(
        &self,
        release_id: Uuid,
        plan: Plan,
        roots: u32,
        saved_digest: String,
    ) -> anyhow::Result<()> {
        self.record(
            release_id,
            ReleasePolicyEvent::PlanReduced {
                plan,
                roots,
                saved_digest,
                reduced_at: Utc::now(),
            },
        )
        .await
    }

    pub async fn record_unavailable(
        &self,
        release_id: Uuid,
        saved_digest: String,
        reason: &str,
    ) -> anyhow::Result<()> {
        self.record(
            release_id,
            ReleasePolicyEvent::PlanUnavailable {
                saved_digest,
                reason: reason.into(),
                at: Utc::now(),
            },
        )
        .await
    }

    /// The reduced plan, only if it describes the saved plan `saved_digest`.
    pub async fn plan(&self, release_id: Uuid, saved_digest: &str) -> anyhow::Result<Option<Plan>> {
        let root = self
            .events
            .load_or_default::<ReleasePolicy>(&release_id.to_string())
            .await?;
        Ok(root
            .state
            .plan
            .filter(|p| p.saved_digest == saved_digest)
            .map(|p| p.plan))
    }

    /// The release's latest reduced plan, whichever saved plan it described:
    /// what a policy stage after the plan stage judges, even once the saved
    /// plan is applied or pruned.
    pub async fn latest_plan(&self, release_id: Uuid) -> anyhow::Result<Option<Plan>> {
        let root = self
            .events
            .load_or_default::<ReleasePolicy>(&release_id.to_string())
            .await?;
        Ok(root.state.plan.map(|p| p.plan))
    }

    /// One retry: two replicas can plan the same release around a handover.
    async fn record(&self, release_id: Uuid, event: ReleasePolicyEvent) -> anyhow::Result<()> {
        match self.append(release_id, event.clone()).await {
            Err(e) if is_conflict(&e) => self.append(release_id, event).await,
            other => other,
        }
    }

    async fn append(&self, release_id: Uuid, event: ReleasePolicyEvent) -> anyhow::Result<()> {
        let mut root = self
            .events
            .load_or_default::<ReleasePolicy>(&release_id.to_string())
            .await?;
        root.record_many(vec![event]);
        let mut scope = self.events.begin_transaction().await?;
        scope.save(&mut root).await?;
        scope.commit().await?;
        Ok(())
    }
}

fn is_conflict(e: &anyhow::Error) -> bool {
    matches!(
        e.downcast_ref::<mire::EventStoreError>(),
        Some(mire::EventStoreError::ConcurrencyConflict { .. })
    )
}
