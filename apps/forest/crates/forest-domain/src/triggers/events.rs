use mire::EventData;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct TriggerPatterns {
    pub branch: Option<String>,
    pub title: Option<String>,
    pub author: Option<String>,
    pub commit_message: Option<String>,
    pub source_type: Option<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct TriggerTargets {
    pub environments: Vec<String>,
    pub destinations: Vec<String>,
}

/// The stored contract, variant names and serde tags alike: `tests.rs` pins the JSON and the
/// `event_type` strings, because a change to either stops old events loading.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type")]
pub enum TriggerEvent {
    Created {
        trigger_id: Uuid,
        project_id: Uuid,
        name: String,
        patterns: TriggerPatterns,
        targets: TriggerTargets,
        force_release: bool,
        use_pipeline: bool,
    },
    Updated {
        patterns: Option<TriggerPatterns>,
        targets: Option<TriggerTargets>,
        force_release: Option<bool>,
        use_pipeline: Option<bool>,
    },
    EnabledToggled {
        enabled: bool,
    },
    Deleted,
}

impl EventData for TriggerEvent {
    fn event_type(&self) -> &'static str {
        match self {
            TriggerEvent::Created { .. } => "trigger.created",
            TriggerEvent::Updated { .. } => "trigger.updated",
            TriggerEvent::EnabledToggled { .. } => "trigger.enabled_toggled",
            TriggerEvent::Deleted => "trigger.deleted",
        }
    }
}
