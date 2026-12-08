use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

/// A plan stage parks once per intent, a deploy environment waits on
/// approval policies once per intent, and each resolves once, so the stream
/// holds a request and one outcome and has no snapshot.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, mire::EventData)]
#[serde(tag = "type", rename_all = "snake_case")]
#[mire(entity = "forest-approval")]
pub enum ApprovalEvent {
    Requested {
        #[serde(default)]
        kind: ApprovalKind,
        organisation: String,
        project: String,
        intent_id: Uuid,
        stage_id: String,
        environment: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        release_slug: Option<String>,
        #[serde(default)]
        approvers: Vec<Uuid>,
        requested_at: DateTime<Utc>,
    },
    Approved {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        by: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        by_user_id: Option<Uuid>,
        at: DateTime<Utc>,
    },
    Rejected {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        by: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        by_user_id: Option<Uuid>,
        at: DateTime<Utc>,
    },
    Closed {
        reason: CloseReason,
        at: DateTime<Utc>,
    },
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ApprovalKind {
    #[default]
    Plan,
    Policy,
}

impl ApprovalKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Plan => "plan",
            Self::Policy => "policy",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CloseReason {
    Superseded,
    Stale,
    Cancelled,
    Finished,
    Waived,
}

impl CloseReason {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Superseded => "superseded",
            Self::Stale => "stale",
            Self::Cancelled => "cancelled",
            Self::Finished => "finished",
            Self::Waived => "waived",
        }
    }
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub enum ApprovalState {
    #[default]
    NonExistent,
    Open,
    Approved,
    Rejected,
    Closed,
}

#[derive(Debug, Default)]
pub struct Approval {
    pub state: ApprovalState,
}

impl mire::Aggregate for Approval {
    type Event = ApprovalEvent;

    fn stream_category() -> &'static str {
        "forest-approval"
    }

    fn apply(&mut self, event: &ApprovalEvent) {
        self.state = match event {
            ApprovalEvent::Requested { .. } => ApprovalState::Open,
            ApprovalEvent::Approved { .. } => ApprovalState::Approved,
            ApprovalEvent::Rejected { .. } => ApprovalState::Rejected,
            ApprovalEvent::Closed { .. } => ApprovalState::Closed,
        };
    }
}

pub fn plan_stream_id(intent_id: Uuid, stage_id: &str) -> String {
    format!("{intent_id}/plan/{stage_id}")
}

pub fn policy_stream_id(intent_id: Uuid, environment: &str) -> String {
    format!("{intent_id}/policy/{environment}")
}

#[derive(Debug, Clone)]
pub struct ApprovalRequest {
    pub kind: ApprovalKind,
    pub organisation: String,
    pub project: String,
    pub intent_id: Uuid,
    pub stage_id: String,
    pub environment: String,
    pub release_slug: Option<String>,
    pub approvers: Vec<Uuid>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Decider {
    pub username: String,
    pub user_id: Option<Uuid>,
}

#[derive(Debug, Clone)]
pub enum ApprovalCommand {
    Request {
        request: ApprovalRequest,
        at: DateTime<Utc>,
    },
    Approve {
        by: Option<Decider>,
        at: DateTime<Utc>,
    },
    Reject {
        by: Option<Decider>,
        at: DateTime<Utc>,
    },
    Close {
        reason: CloseReason,
        at: DateTime<Utc>,
    },
}

impl mire::Command for ApprovalCommand {
    type Aggregate = Approval;
    type Error = std::convert::Infallible;
    type Events = Vec<ApprovalEvent>;

    fn handle(self, state: &Approval) -> Result<Self::Events, Self::Error> {
        let event = match (self, state.state) {
            (ApprovalCommand::Request { request, at }, ApprovalState::NonExistent) => {
                ApprovalEvent::Requested {
                    kind: request.kind,
                    organisation: request.organisation,
                    project: request.project,
                    intent_id: request.intent_id,
                    stage_id: request.stage_id,
                    environment: request.environment,
                    release_slug: request.release_slug,
                    approvers: request.approvers,
                    requested_at: at,
                }
            }
            (ApprovalCommand::Approve { by, at }, ApprovalState::Open) => {
                let (by, by_user_id) = split(by);
                ApprovalEvent::Approved { by, by_user_id, at }
            }
            (ApprovalCommand::Reject { by, at }, ApprovalState::Open) => {
                let (by, by_user_id) = split(by);
                ApprovalEvent::Rejected { by, by_user_id, at }
            }
            (ApprovalCommand::Close { reason, at }, ApprovalState::Open) => {
                ApprovalEvent::Closed { reason, at }
            }
            _ => return Ok(vec![]),
        };
        Ok(vec![event])
    }
}

fn split(by: Option<Decider>) -> (Option<String>, Option<Uuid>) {
    by.map_or((None, None), |d| (Some(d.username), d.user_id))
}

#[cfg(test)]
#[path = "approval_tests.rs"]
mod tests;
