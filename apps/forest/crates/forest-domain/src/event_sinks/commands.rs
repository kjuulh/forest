use chrono::{DateTime, Utc};

use super::events::{Definition, EventSinkEvent, Filters};
use super::mapping::compile;
use super::{EventSink, EventSinkStatus};

pub const MAX_NAME_CHARS: usize = 64;
pub const MAX_FILTER_ENTRIES: usize = 100;
pub const MAX_FILTER_CHARS: usize = 128;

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

/// The secret-name rule `forest-models` also carries. The domain owns the rules a definition is
/// validated against but cannot depend on `forest-models`, so the same check lives here too.
fn is_valid_secret_name(name: &str) -> bool {
    (1..=128).contains(&name.len())
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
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
        && !is_valid_secret_name(credential)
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

/// Normalised and compiled: the two pure checks a command runs before it writes. The credential's
/// existence is a port read the command performs after this, because a secret lives outside the
/// domain.
pub fn prepare_definition(definition: Definition) -> Result<Definition, EventSinkError> {
    let definition = normalise(definition)?;
    compile(&definition.mapping)
        .map_err(|e| EventSinkError::Invalid(format!("the mapping does not compile: {e}")))?;
    Ok(definition)
}
