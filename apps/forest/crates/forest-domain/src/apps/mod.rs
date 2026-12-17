mod commands;
mod events;
#[cfg(test)]
mod tests;

use std::time::Duration;

use chrono::{DateTime, Utc};
use mire::Aggregate;
use uuid::Uuid;

pub use commands::{AppCommand, CreateAppParams};
pub use events::AppEvent;

pub const APP_PERMISSION: &str = "assertions:issue";
pub const MAX_APP_TOKEN_LIFETIME: Duration = Duration::from_secs(90 * 24 * 60 * 60);

pub fn grants_assertions(permissions: &[String]) -> bool {
    permissions.iter().any(|p| p == APP_PERMISSION)
}

pub struct CreatedAppToken {
    pub token_id: Uuid,
    pub raw_token: String,
    pub name: String,
    pub expires_at: Option<DateTime<Utc>>,
    pub created_at: DateTime<Utc>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AppStatus {
    NonExistent,
    Active,
    Deleted,
}

#[derive(Debug)]
pub struct AppAggregate {
    pub status: AppStatus,
    pub app_id: Option<Uuid>,
    pub organisation_id: Option<Uuid>,
    pub name: String,
    pub description: Option<String>,
    pub permissions: serde_json::Value,
    pub suspended: bool,
    pub created_by: Option<Uuid>,
    pub token_ids: Vec<Uuid>,
}

impl Default for AppAggregate {
    fn default() -> Self {
        Self {
            status: AppStatus::NonExistent,
            app_id: None,
            organisation_id: None,
            name: String::new(),
            description: None,
            permissions: serde_json::Value::Null,
            suspended: false,
            created_by: None,
            token_ids: Vec::new(),
        }
    }
}

impl Aggregate for AppAggregate {
    type Event = AppEvent;

    fn stream_category() -> &'static str {
        "app"
    }

    fn apply(&mut self, event: &AppEvent) {
        match event {
            AppEvent::Created {
                app_id,
                organisation_id,
                name,
                description,
                permissions,
                created_by,
            } => {
                self.status = AppStatus::Active;
                self.app_id = Some(*app_id);
                self.organisation_id = Some(*organisation_id);
                self.name.clone_from(name);
                self.description.clone_from(description);
                self.permissions.clone_from(permissions);
                self.suspended = false;
                self.created_by = Some(*created_by);
            }
            AppEvent::Suspended => {
                self.suspended = true;
            }
            AppEvent::Unsuspended => {
                self.suspended = false;
            }
            AppEvent::Deleted => {
                self.status = AppStatus::Deleted;
            }
            AppEvent::TokenCreated { token_id, .. } => {
                self.token_ids.push(*token_id);
            }
            AppEvent::TokenRevoked { token_id } => {
                self.token_ids.retain(|id| id != token_id);
            }
        }
    }
}

pub fn stream_key(organisation_id: &Uuid, name: &str) -> String {
    format!("{organisation_id}/{name}")
}
