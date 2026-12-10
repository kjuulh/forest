use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

pub const MAX_NAME_CHARS: usize = 64;
pub const MAX_FILTER_ENTRIES: usize = 100;
pub const MAX_FILTER_CHARS: usize = 128;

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

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum EventSinkStatus {
    #[default]
    NonExistent,
    Active,
    Deleted,
}

#[derive(Debug, Default, Clone)]
pub struct EventSink {
    pub status: EventSinkStatus,
    pub id: String,
    pub definition: Definition,
    /// Every id this name has had, so a repeated import of a sink that was
    /// deleted since stays deleted.
    pub ids: Vec<String>,
}

impl mire::Aggregate for EventSink {
    type Event = EventSinkEvent;

    fn stream_category() -> &'static str {
        "forest-event-sink"
    }

    fn apply(&mut self, event: &EventSinkEvent) {
        match event {
            EventSinkEvent::Created { id, definition, .. } => {
                self.status = EventSinkStatus::Active;
                self.id = id.clone();
                self.definition = definition.clone();
                if !self.ids.contains(id) {
                    self.ids.push(id.clone());
                }
            }
            EventSinkEvent::Configured { definition, .. } => {
                self.definition = definition.clone();
            }
            EventSinkEvent::Deleted { .. } => {
                self.status = EventSinkStatus::Deleted;
                self.definition = Definition::default();
            }
        }
    }
}

/// Organisation names and sink names both exclude '/', so the id is
/// injective.
pub fn stream_id(organisation: &str, name: &str) -> String {
    format!("{organisation}/{name}")
}

#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum EventSinkError {
    #[error("the event sink does not exist")]
    NotFound,
    #[error("an event sink with this name already exists with another definition")]
    AlreadyExists,
    #[error("{0}")]
    Invalid(String),
}

pub fn is_valid_name(name: &str) -> bool {
    (1..=MAX_NAME_CHARS).contains(&name.len())
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
}

pub fn validate_name(name: &str) -> Result<(), EventSinkError> {
    if is_valid_name(name) {
        Ok(())
    } else {
        Err(EventSinkError::Invalid(format!(
            "an event sink name is 1-{MAX_NAME_CHARS} characters of A-Z, a-z, 0-9, '-', '_' and '.'"
        )))
    }
}

/// Trims every value, drops empty ones and duplicates, and checks the shape
/// the delivery side relies on. The mapping is compiled separately.
pub fn normalise(mut definition: Definition) -> Result<Definition, EventSinkError> {
    definition.sink = definition.sink.trim().to_string();
    if !is_valid_name(&definition.sink) {
        return Err(EventSinkError::Invalid(format!(
            "a sink kind is 1-{MAX_NAME_CHARS} characters of A-Z, a-z, 0-9, '-', '_' and '.'"
        )));
    }
    definition.credential = definition
        .credential
        .map(|c| c.trim().to_string())
        .filter(|c| !c.is_empty());
    if let Some(credential) = &definition.credential
        && !forest_models::secret_reference::is_valid_secret_name(credential)
    {
        return Err(EventSinkError::Invalid(
            "a credential is the name of an organisation secret: 1-128 characters of A-Z, a-z, \
             0-9, '-', '_' and '.'"
                .into(),
        ));
    }
    let Filters {
        projects,
        environments,
        event_types,
    } = definition.filters;
    definition.filters = Filters {
        projects: normalise_list("projects", projects, false)?,
        environments: normalise_list("environments", environments, false)?,
        event_types: normalise_list("event_types", event_types, true)?,
    };
    Ok(definition)
}

fn normalise_list(
    field: &str,
    values: Vec<String>,
    globs: bool,
) -> Result<Vec<String>, EventSinkError> {
    let mut out: Vec<String> = Vec::new();
    for value in values {
        let value = value.trim().to_string();
        if value.is_empty() || out.contains(&value) {
            continue;
        }
        if value.chars().count() > MAX_FILTER_CHARS
            || value.chars().any(|c| c.is_control() || c == ',')
        {
            return Err(EventSinkError::Invalid(format!(
                "{field} entries are at most {MAX_FILTER_CHARS} characters without commas"
            )));
        }
        let wildcard = value.contains('*');
        let prefix_glob = globs
            && value.ends_with(".*")
            && value.len() > 2
            && !value[..value.len() - 1].contains('*');
        if wildcard && !prefix_glob {
            return Err(EventSinkError::Invalid(if globs {
                format!("{field} take '*' only as a trailing '.*', such as 'deployment.*'")
            } else {
                format!("{field} take exact names; '*' is not a wildcard there")
            }));
        }
        out.push(value);
    }
    if out.len() > MAX_FILTER_ENTRIES {
        return Err(EventSinkError::Invalid(format!(
            "{field} has more than {MAX_FILTER_ENTRIES} entries"
        )));
    }
    Ok(out)
}

/// Fields to change; `None` leaves one as it is.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Changes {
    pub sink: Option<String>,
    /// `Some(None)` clears the credential.
    pub credential: Option<Option<String>>,
    pub filters: Option<Filters>,
    pub mapping: Option<String>,
    pub enabled: Option<bool>,
}

impl Changes {
    pub fn apply_to(self, current: &Definition) -> Definition {
        Definition {
            sink: self.sink.unwrap_or_else(|| current.sink.clone()),
            credential: self
                .credential
                .unwrap_or_else(|| current.credential.clone()),
            filters: self.filters.unwrap_or_else(|| current.filters.clone()),
            mapping: self.mapping.unwrap_or_else(|| current.mapping.clone()),
            enabled: self.enabled.unwrap_or(current.enabled),
        }
    }
}

pub enum EventSinkCommand {
    /// `definition` must already be normalised.
    Create {
        id: String,
        organisation: String,
        name: String,
        definition: Definition,
        by: String,
        at: DateTime<Utc>,
    },
    /// Keeps a pre-existing id. Recording nothing when this name has had the
    /// id before makes a re-run harmless, even after a delete.
    Import {
        id: String,
        organisation: String,
        name: String,
        definition: Definition,
        by: String,
        at: DateTime<Utc>,
    },
    /// The resulting definition must already be normalised.
    Configure {
        definition: Definition,
        by: String,
        at: DateTime<Utc>,
    },
    Delete {
        by: String,
        at: DateTime<Utc>,
    },
}

impl mire::Command for EventSinkCommand {
    type Aggregate = EventSink;
    type Error = EventSinkError;
    type Events = Vec<EventSinkEvent>;

    fn handle(self, sink: &EventSink) -> Result<Self::Events, Self::Error> {
        match self {
            EventSinkCommand::Create {
                id,
                organisation,
                name,
                definition,
                by,
                at,
            } => match sink.status {
                EventSinkStatus::Active if sink.definition == definition => Ok(vec![]),
                EventSinkStatus::Active => Err(EventSinkError::AlreadyExists),
                _ => Ok(vec![EventSinkEvent::Created {
                    id,
                    organisation,
                    name,
                    definition,
                    imported: false,
                    created_by: by,
                    at,
                }]),
            },
            EventSinkCommand::Import {
                id,
                organisation,
                name,
                definition,
                by,
                at,
            } => {
                if sink.ids.contains(&id) {
                    return Ok(vec![]);
                }
                if sink.status == EventSinkStatus::Active {
                    return Err(EventSinkError::AlreadyExists);
                }
                Ok(vec![EventSinkEvent::Created {
                    id,
                    organisation,
                    name,
                    definition,
                    imported: true,
                    created_by: by,
                    at,
                }])
            }
            EventSinkCommand::Configure { definition, by, at } => {
                if sink.status != EventSinkStatus::Active {
                    return Err(EventSinkError::NotFound);
                }
                if definition == sink.definition {
                    return Ok(vec![]);
                }
                Ok(vec![EventSinkEvent::Configured { definition, by, at }])
            }
            EventSinkCommand::Delete { by, at } => match sink.status {
                EventSinkStatus::Active => Ok(vec![EventSinkEvent::Deleted {
                    id: sink.id.clone(),
                    by,
                    at,
                }]),
                _ => Err(EventSinkError::NotFound),
            },
        }
    }
}

#[cfg(test)]
#[path = "event_sink_tests.rs"]
mod tests;
