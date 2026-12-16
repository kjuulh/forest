use chrono::Utc;
use forest_policy::Plan;
use mire::EventStore;
use uuid::Uuid;

use crate::domains::release_policy::{ReleasePolicy, ReleasePolicyEvent};

pub(crate) const MERGE_AUTO_APPROVAL_KEY: &str = "forest_merge_auto_approval";
pub(crate) const MERGE_AUTO_APPROVAL_REASON: &str = "auto-approved by policy: GitHub merge";
const MERGE_AUTO_APPROVAL_POLICY: &str = "on-merge";

/// Called after planning succeeds and while the coordinator holds the intent lock.
pub(crate) async fn may_auto_approve_merge(
    state: &crate::State,
    intent_id: Uuid,
    stage_id: &str,
) -> bool {
    match forest_persistence::repositories::release_intents::merge_approval_opted_in(
        &state.db,
        intent_id,
        stage_id,
        MERGE_AUTO_APPROVAL_KEY,
        MERGE_AUTO_APPROVAL_POLICY,
    )
    .await
    {
        Ok(enabled) => enabled,
        Err(_) => {
            tracing::warn!(%intent_id, stage_id, "could not read merge approval policy; manual approval required");
            false
        }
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
