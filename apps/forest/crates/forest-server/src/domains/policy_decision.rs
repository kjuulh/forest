use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

/// Written once per plan or policy stage and release intent, evaluations and
/// decision in one save, so the stream is bounded and has no snapshot.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, mire::EventData)]
#[serde(tag = "type", rename_all = "snake_case")]
#[mire(entity = "forest-policy-decision")]
pub enum PolicyDecisionEvent {
    PolicyEvaluated {
        intent_id: Uuid,
        stage_id: String,
        /// None at a policy stage with no plan stage before it.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        release_id: Option<Uuid>,
        destination: String,
        policy: String,
        version: Option<u32>,
        hash: Option<String>,
        input_digest: String,
        outcome: PolicyOutcome,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        route: Option<String>,
        reason: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        error: Option<String>,
        #[serde(default)]
        log: Vec<String>,
        mode: PolicyMode,
        enforced: bool,
        duration_ms: u64,
        at: DateTime<Utc>,
    },
    PolicyDecided {
        intent_id: Uuid,
        stage_id: String,
        outcome: PolicyOutcome,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        route: Option<String>,
        reason: String,
        mode: PolicyMode,
        enforced: bool,
        /// A policy stage only: the route it takes, or in shadow would take.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        stage_route: Option<String>,
        at: DateTime<Utc>,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PolicyOutcome {
    Approve,
    RequireHuman,
    Deny,
    Route,
}

impl PolicyOutcome {
    pub fn split(outcome: &forest_policy::Outcome) -> (Self, Option<String>) {
        match outcome {
            forest_policy::Outcome::Approve => (Self::Approve, None),
            forest_policy::Outcome::RequireHuman => (Self::RequireHuman, None),
            forest_policy::Outcome::Deny => (Self::Deny, None),
            forest_policy::Outcome::Route(r) => (Self::Route, Some(r.clone())),
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Approve => "approve",
            Self::RequireHuman => "require_human",
            Self::Deny => "deny",
            Self::Route => "route",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PolicyMode {
    Shadow,
}

impl PolicyMode {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Shadow => "shadow",
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct RecordedEvaluation {
    pub release_id: Option<Uuid>,
    pub destination: String,
    pub policy: String,
    pub version: Option<u32>,
    pub hash: Option<String>,
    pub input_digest: String,
    pub outcome: PolicyOutcome,
    pub route: Option<String>,
    pub reason: String,
    pub error: Option<String>,
    pub log: Vec<String>,
    pub duration_ms: u64,
}

#[derive(Debug, Clone, PartialEq)]
pub struct RecordedDecision {
    pub outcome: PolicyOutcome,
    pub route: Option<String>,
    pub reason: String,
    pub mode: PolicyMode,
    pub enforced: bool,
    pub stage_route: Option<String>,
    pub at: DateTime<Utc>,
}

#[derive(Debug, Default)]
pub struct PolicyDecision {
    pub evaluations: Vec<RecordedEvaluation>,
    pub decided: Option<RecordedDecision>,
}

impl mire::Aggregate for PolicyDecision {
    type Event = PolicyDecisionEvent;

    fn stream_category() -> &'static str {
        "forest-policy-decision"
    }

    fn apply(&mut self, event: &PolicyDecisionEvent) {
        match event {
            PolicyDecisionEvent::PolicyEvaluated {
                release_id,
                destination,
                policy,
                version,
                hash,
                input_digest,
                outcome,
                route,
                reason,
                error,
                log,
                duration_ms,
                ..
            } => self.evaluations.push(RecordedEvaluation {
                release_id: *release_id,
                destination: destination.clone(),
                policy: policy.clone(),
                version: *version,
                hash: hash.clone(),
                input_digest: input_digest.clone(),
                outcome: *outcome,
                route: route.clone(),
                reason: reason.clone(),
                error: error.clone(),
                log: log.clone(),
                duration_ms: *duration_ms,
            }),
            PolicyDecisionEvent::PolicyDecided {
                outcome,
                route,
                reason,
                mode,
                enforced,
                stage_route,
                at,
                ..
            } => {
                self.decided = Some(RecordedDecision {
                    outcome: *outcome,
                    route: route.clone(),
                    reason: reason.clone(),
                    mode: *mode,
                    enforced: *enforced,
                    stage_route: stage_route.clone(),
                    at: *at,
                })
            }
        }
    }
}

/// Injective although a stage id may contain '/': the UUID has a fixed length.
pub fn stream_id(intent_id: Uuid, stage_id: &str) -> String {
    format!("{intent_id}/{stage_id}")
}

/// Records the evaluations and their combined decision, or nothing when the
/// stage already has a decision.
pub struct Decide {
    pub events: Vec<PolicyDecisionEvent>,
}

impl mire::Command for Decide {
    type Aggregate = PolicyDecision;
    type Error = std::convert::Infallible;
    type Events = Vec<PolicyDecisionEvent>;

    fn handle(self, current: &PolicyDecision) -> Result<Self::Events, Self::Error> {
        if current.decided.is_some() {
            return Ok(vec![]);
        }
        Ok(self.events)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use mire::Aggregate;

    #[test]
    fn a_decision_is_kept_with_the_evaluations_behind_it() {
        let mut state = PolicyDecision::default();
        let intent_id = Uuid::now_v7();
        state.apply(&PolicyDecisionEvent::PolicyEvaluated {
            intent_id,
            stage_id: "plan-prod".into(),
            release_id: Some(Uuid::now_v7()),
            destination: "prod".into(),
            policy: "image-only".into(),
            version: Some(3),
            hash: Some("abcd".into()),
            input_digest: "d".into(),
            outcome: PolicyOutcome::Approve,
            route: None,
            reason: "image only".into(),
            error: None,
            log: vec![],
            mode: PolicyMode::Shadow,
            enforced: false,
            duration_ms: 1,
            at: Utc::now(),
        });
        assert!(state.decided.is_none());
        state.apply(&PolicyDecisionEvent::PolicyDecided {
            intent_id,
            stage_id: "plan-prod".into(),
            outcome: PolicyOutcome::Approve,
            route: None,
            reason: "image only".into(),
            mode: PolicyMode::Shadow,
            enforced: false,
            stage_route: None,
            at: Utc::now(),
        });
        assert_eq!(state.evaluations.len(), 1);
        let decided = state.decided.expect("decided");
        assert_eq!(decided.outcome, PolicyOutcome::Approve);
        assert!(!decided.enforced);
    }

    #[test]
    fn a_stage_that_has_a_decision_records_nothing_more() {
        use mire::Command;
        let state = PolicyDecision {
            evaluations: vec![],
            decided: Some(RecordedDecision {
                outcome: PolicyOutcome::RequireHuman,
                route: None,
                reason: "r".into(),
                mode: PolicyMode::Shadow,
                enforced: false,
                stage_route: None,
                at: Utc::now(),
            }),
        };
        let events = Decide {
            events: vec![PolicyDecisionEvent::PolicyDecided {
                intent_id: Uuid::nil(),
                stage_id: "s".into(),
                outcome: PolicyOutcome::Approve,
                route: None,
                reason: "again".into(),
                mode: PolicyMode::Shadow,
                enforced: false,
                stage_route: None,
                at: Utc::now(),
            }],
        }
        .handle(&state)
        .unwrap();
        assert!(events.is_empty());
    }

    #[test]
    fn the_event_names_shadow_mode_and_the_outcome_plainly() {
        let event = PolicyDecisionEvent::PolicyDecided {
            intent_id: Uuid::nil(),
            stage_id: "s".into(),
            outcome: PolicyOutcome::RequireHuman,
            route: None,
            reason: "r".into(),
            mode: PolicyMode::Shadow,
            enforced: false,
            stage_route: None,
            at: Utc::now(),
        };
        let json = serde_json::to_value(&event).unwrap();
        assert_eq!(json["type"], "policy_decided");
        assert_eq!(json["outcome"], "require_human");
        assert_eq!(json["mode"], "shadow");
        assert_eq!(json["enforced"], false);
        assert!(json.get("stage_route").is_none());
    }

    #[test]
    fn a_decision_recorded_before_policy_stages_still_reads() {
        let event: PolicyDecisionEvent = serde_json::from_value(serde_json::json!({
            "type": "policy_evaluated", "intent_id": Uuid::nil(), "stage_id": "plan-prod",
            "release_id": Uuid::nil(), "destination": "prod", "policy": "p",
            "version": 1, "hash": "h", "input_digest": "d", "outcome": "approve",
            "reason": "r", "mode": "shadow", "enforced": false, "duration_ms": 1,
            "at": "2026-12-03T00:00:00Z"
        }))
        .unwrap();
        let PolicyDecisionEvent::PolicyEvaluated { release_id, .. } = event else {
            panic!("expected an evaluation");
        };
        assert_eq!(release_id, Some(Uuid::nil()));
    }
}
