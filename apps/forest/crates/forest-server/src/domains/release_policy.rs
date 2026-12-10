use chrono::{DateTime, Utc};
use forest_policy::Plan;
use serde::{Deserialize, Serialize};

/// What policies know about one release. The plan here is the reduced form
/// from `forest_policy::reduce`: sensitive and secret-prone values never
/// enter this stream. Every event names the saved plan it describes, so a
/// reader judges only the plan that will be applied.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, mire::EventData)]
#[serde(tag = "type", rename_all = "snake_case")]
#[mire(entity = "forest-release-policy")]
pub enum ReleasePolicyEvent {
    PlanReduced {
        plan: Plan,
        roots: u32,
        saved_digest: String,
        reduced_at: DateTime<Utc>,
    },
    PlanUnavailable {
        saved_digest: String,
        reason: String,
        at: DateTime<Utc>,
    },
}

#[derive(Debug, Clone, PartialEq)]
pub struct RecordedPlan {
    pub plan: Plan,
    pub saved_digest: String,
}

#[derive(Debug, Default)]
pub struct ReleasePolicy {
    pub plan: Option<RecordedPlan>,
}

impl mire::Aggregate for ReleasePolicy {
    type Event = ReleasePolicyEvent;

    fn stream_category() -> &'static str {
        "forest-release-policy"
    }

    fn apply(&mut self, event: &ReleasePolicyEvent) {
        self.plan = match event {
            ReleasePolicyEvent::PlanReduced {
                plan, saved_digest, ..
            } => Some(RecordedPlan {
                plan: plan.clone(),
                saved_digest: saved_digest.clone(),
            }),
            ReleasePolicyEvent::PlanUnavailable { .. } => None,
        };
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use mire::Aggregate;

    #[test]
    fn an_unavailable_plan_replaces_an_earlier_one() {
        let mut state = ReleasePolicy::default();
        state.apply(&ReleasePolicyEvent::PlanReduced {
            plan: Plan::default(),
            roots: 1,
            saved_digest: "a".into(),
            reduced_at: Utc::now(),
        });
        state.apply(&ReleasePolicyEvent::PlanUnavailable {
            saved_digest: "b".into(),
            reason: "x".into(),
            at: Utc::now(),
        });
        assert!(state.plan.is_none());
    }
}
