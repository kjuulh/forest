use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Filters {
    #[serde(default)]
    pub projects: Vec<String>,
    #[serde(default)]
    pub environments: Vec<String>,
    #[serde(default)]
    pub event_types: Vec<String>,
}

impl Filters {
    pub fn matches(&self, project: &str, environment: &str, event_type: &str) -> bool {
        list_matches(&self.projects, project, false)
            && list_matches(&self.environments, environment, false)
            && list_matches(&self.event_types, event_type, true)
    }
}

fn list_matches(list: &[String], value: &str, globs: bool) -> bool {
    list.is_empty()
        || list.iter().any(|want| match want.strip_suffix('*') {
            Some(prefix) if globs && prefix.ends_with('.') => value.starts_with(prefix),
            _ => want == value,
        })
}

/// Holds no secret material: `credential` names an organisation secret.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Definition {
    pub sink: String,
    #[serde(default)]
    pub credential: Option<String>,
    #[serde(default)]
    pub filters: Filters,
    pub mapping: String,
    pub enabled: bool,
}

/// One organisation event sink. Events carry the whole definition, never a
/// change to it, so replay converges. The stream grows only when a definition
/// actually changes (an unchanged update records nothing), which is a handful
/// of edits over a sink's life, so it has no snapshot.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, mire::EventData)]
#[serde(tag = "type", rename_all = "snake_case")]
#[mire(entity = "forest-event-sink")]
pub enum EventSinkEvent {
    Created {
        id: String,
        organisation: String,
        name: String,
        definition: Definition,
        #[serde(default)]
        imported: bool,
        created_by: String,
        at: DateTime<Utc>,
    },
    Configured {
        definition: Definition,
        by: String,
        at: DateTime<Utc>,
    },
    Deleted {
        id: String,
        by: String,
        at: DateTime<Utc>,
    },
}
