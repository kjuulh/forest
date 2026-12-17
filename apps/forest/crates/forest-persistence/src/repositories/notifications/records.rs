use forest_domain::identity::Actor;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ReleaseContext {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub slug: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub artifact_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub release_intent_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub destination: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub environment: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_username: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_email: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_user_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_attribution: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub commit_sha: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub commit_branch: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub context_title: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub context_description: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub context_web: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub context_pr: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_type: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub run_url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub commit_message: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub repo_url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error_message: Option<String>,
    #[serde(default)]
    pub destination_count: i32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Audience {
    Personal(Uuid),
    Fleet(Uuid),
}

impl Audience {
    pub fn reader(&self) -> Uuid {
        match self {
            Audience::Personal(id) | Audience::Fleet(id) => *id,
        }
    }

    pub fn owner_filter(&self) -> Option<String> {
        match self {
            Audience::Personal(id) => Some(id.to_string()),
            Audience::Fleet(_) => None,
        }
    }

    pub fn from_actor(actor: &Actor) -> Self {
        match actor {
            Actor::User { user_id } => Audience::Personal(*user_id),
            Actor::App { .. } | Actor::ServiceAccount { .. } => Audience::Fleet(actor.actor_id()),
        }
    }
}

#[derive(Debug, Clone)]
pub struct NotificationRecord {
    pub id: Uuid,
    pub sequence: i64,
    pub notification_type: String,
    pub title: String,
    pub body: String,
    pub organisation: String,
    pub project: String,
    pub release_context: ReleaseContext,
    pub created_at: chrono::DateTime<chrono::Utc>,
}

#[derive(Debug, Clone)]
pub struct NotificationPreferenceRecord {
    pub id: Uuid,
    pub user_id: Uuid,
    pub notification_type: String,
    pub channel: String,
    pub enabled: bool,
}
