use mire::EventData;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type")]
pub enum AppEvent {
    Created {
        app_id: Uuid,
        organisation_id: Uuid,
        name: String,
        description: Option<String>,
        permissions: serde_json::Value,
        created_by: Uuid,
    },
    Suspended,
    Unsuspended,
    Deleted,
    TokenCreated {
        token_id: Uuid,
        name: String,
        expires_at: Option<String>,
    },
    TokenRevoked {
        token_id: Uuid,
    },
}

impl EventData for AppEvent {
    fn event_type(&self) -> &'static str {
        match self {
            AppEvent::Created { .. } => "app.created",
            AppEvent::Suspended => "app.suspended",
            AppEvent::Unsuspended => "app.unsuspended",
            AppEvent::Deleted => "app.deleted",
            AppEvent::TokenCreated { .. } => "app.token_created",
            AppEvent::TokenRevoked { .. } => "app.token_revoked",
        }
    }
}
