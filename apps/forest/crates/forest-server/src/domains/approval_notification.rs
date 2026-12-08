use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

/// One stream per approval and recipient, so a stream holds the single
/// delivery and has no snapshot. Its own category keeps a delivery off the
/// approval's stream, where it would race the coordinator's writes.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, mire::EventData)]
#[serde(tag = "type", rename_all = "snake_case")]
#[mire(entity = "forest-approval-notification")]
pub enum ApprovalNotificationEvent {
    Notified {
        organisation: String,
        approval_id: String,
        recipient_user_id: Uuid,
        slack_team_id: String,
        slack_channel: String,
        slack_ts: String,
        at: DateTime<Utc>,
    },
}

#[derive(Debug, Default)]
pub struct ApprovalNotification {
    pub notified: bool,
}

impl mire::Aggregate for ApprovalNotification {
    type Event = ApprovalNotificationEvent;

    fn stream_category() -> &'static str {
        "forest-approval-notification"
    }

    fn apply(&mut self, event: &ApprovalNotificationEvent) {
        match event {
            ApprovalNotificationEvent::Notified { .. } => self.notified = true,
        }
    }
}

/// Approval ids contain `/`, but a UUID never does, so splitting at the last
/// `/` recovers both parts.
pub fn stream_id(approval_id: &str, recipient_user_id: Uuid) -> String {
    format!("{approval_id}/{recipient_user_id}")
}

#[derive(Debug, Clone)]
pub struct RecordNotification {
    pub organisation: String,
    pub approval_id: String,
    pub recipient_user_id: Uuid,
    pub slack_team_id: String,
    pub slack_channel: String,
    pub slack_ts: String,
    pub at: DateTime<Utc>,
}

impl mire::Command for RecordNotification {
    type Aggregate = ApprovalNotification;
    type Error = std::convert::Infallible;
    type Events = Vec<ApprovalNotificationEvent>;

    fn handle(self, state: &ApprovalNotification) -> Result<Self::Events, Self::Error> {
        if state.notified {
            return Ok(vec![]);
        }
        Ok(vec![ApprovalNotificationEvent::Notified {
            organisation: self.organisation,
            approval_id: self.approval_id,
            recipient_user_id: self.recipient_user_id,
            slack_team_id: self.slack_team_id,
            slack_channel: self.slack_channel,
            slack_ts: self.slack_ts,
            at: self.at,
        }])
    }
}

#[cfg(test)]
#[path = "approval_notification_tests.rs"]
mod tests;
