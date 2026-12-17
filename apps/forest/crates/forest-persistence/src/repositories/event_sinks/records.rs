use chrono::{DateTime, Utc};
use uuid::Uuid;

use forest_domain::event_sinks::{Definition, Filters};

/// The `event_sinks` row: the definition now current, and the revision the client sees.
#[derive(Debug, Clone, PartialEq)]
pub struct EventSinkRecord {
    pub id: Uuid,
    pub organisation: String,
    pub name: String,
    pub definition: Definition,
    pub revision: i64,
    pub created_at: DateTime<Utc>,
    pub created_by: String,
    pub updated_at: DateTime<Utc>,
    pub updated_by: String,
}

/// A `list` filter: only enabled sinks whose filters match this event.
pub struct Matching<'a> {
    pub project: &'a str,
    pub environment: &'a str,
    pub event_type: &'a str,
}

pub(crate) struct Row {
    pub organisation: String,
    pub name: String,
    pub id: Uuid,
    pub sink: String,
    pub credential: Option<String>,
    pub projects: Vec<String>,
    pub environments: Vec<String>,
    pub event_types: Vec<String>,
    pub mapping: String,
    pub enabled: bool,
    pub created_at: DateTime<Utc>,
    pub created_by: String,
    pub updated_at: DateTime<Utc>,
    pub updated_by: String,
    pub stream_version: i64,
}

impl From<Row> for EventSinkRecord {
    fn from(r: Row) -> Self {
        EventSinkRecord {
            id: r.id,
            organisation: r.organisation,
            name: r.name,
            definition: Definition {
                sink: r.sink,
                credential: r.credential,
                filters: Filters {
                    projects: r.projects,
                    environments: r.environments,
                    event_types: r.event_types,
                },
                mapping: r.mapping,
                enabled: r.enabled,
            },
            revision: r.stream_version,
            created_at: r.created_at,
            created_by: r.created_by,
            updated_at: r.updated_at,
            updated_by: r.updated_by,
        }
    }
}
