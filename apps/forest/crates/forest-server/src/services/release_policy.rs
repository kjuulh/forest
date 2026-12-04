use chrono::Utc;
use forest_policy::Plan;
use mire::EventStore;
use uuid::Uuid;

use crate::domains::release_policy::{ReleasePolicy, ReleasePolicyEvent};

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
