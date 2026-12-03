use anyhow::Context;
use chrono::{DateTime, Utc};
use sqlx::{PgConnection, PgPool};
use uuid::Uuid;

use super::EventSinkRecord;
use crate::domains::event_sink::{Definition, EventSinkEvent, Filters};

/// The single definition of what an event-sink event means for the
/// `event_sinks` read model. Guarded by stream version, so replaying an event
/// or applying an older one never moves a row backwards.
pub async fn apply_event_sink(
    organisation: &str,
    name: &str,
    stream_version: i64,
    event: &EventSinkEvent,
    conn: &mut PgConnection,
) -> anyhow::Result<()> {
    match event {
        EventSinkEvent::Created {
            id,
            definition,
            created_by,
            at,
            ..
        } => {
            let id = Uuid::parse_str(id).context("event sink id is not a UUID")?;
            sqlx::query!(
                r#"INSERT INTO event_sinks
                       (organisation, name, id, status, sink, credential, projects, environments,
                        event_types, mapping, enabled, created_at, created_by, updated_at,
                        updated_by, stream_version)
                   VALUES ($1, $2, $3, 'active', $4, $5, $6, $7, $8, $9, $10, $11, $12, $11, $12, $13)
                   ON CONFLICT (organisation, name) DO UPDATE SET
                       id = EXCLUDED.id, status = 'active', sink = EXCLUDED.sink,
                       credential = EXCLUDED.credential, projects = EXCLUDED.projects,
                       environments = EXCLUDED.environments, event_types = EXCLUDED.event_types,
                       mapping = EXCLUDED.mapping, enabled = EXCLUDED.enabled,
                       created_at = EXCLUDED.created_at, created_by = EXCLUDED.created_by,
                       updated_at = EXCLUDED.updated_at, updated_by = EXCLUDED.updated_by,
                       stream_version = EXCLUDED.stream_version
                   WHERE event_sinks.stream_version < EXCLUDED.stream_version"#,
                organisation,
                name,
                id,
                definition.sink,
                definition.credential,
                &definition.filters.projects,
                &definition.filters.environments,
                &definition.filters.event_types,
                definition.mapping,
                definition.enabled,
                at,
                created_by,
                stream_version,
            )
            .execute(conn)
            .await
            .context("project event sink created")?;
        }
        EventSinkEvent::Configured { definition, by, at } => {
            sqlx::query!(
                r#"UPDATE event_sinks
                   SET sink = $3, credential = $4, projects = $5, environments = $6,
                       event_types = $7, mapping = $8, enabled = $9, updated_at = $10,
                       updated_by = $11, stream_version = $12
                   WHERE organisation = $1 AND name = $2 AND stream_version < $12"#,
                organisation,
                name,
                definition.sink,
                definition.credential,
                &definition.filters.projects,
                &definition.filters.environments,
                &definition.filters.event_types,
                definition.mapping,
                definition.enabled,
                at,
                by,
                stream_version,
            )
            .execute(conn)
            .await
            .context("project event sink configured")?;
        }
        EventSinkEvent::Deleted { by, at, .. } => {
            sqlx::query!(
                r#"UPDATE event_sinks
                   SET status = 'deleted', updated_at = $3, updated_by = $4, stream_version = $5
                   WHERE organisation = $1 AND name = $2 AND stream_version < $5"#,
                organisation,
                name,
                at,
                by,
                stream_version,
            )
            .execute(conn)
            .await
            .context("project event sink deleted")?;
        }
    }
    Ok(())
}

struct Row {
    organisation: String,
    name: String,
    id: Uuid,
    sink: String,
    credential: Option<String>,
    projects: Vec<String>,
    environments: Vec<String>,
    event_types: Vec<String>,
    mapping: String,
    enabled: bool,
    created_at: DateTime<Utc>,
    created_by: String,
    updated_at: DateTime<Utc>,
    updated_by: String,
    stream_version: i64,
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

pub async fn get(
    db: &PgPool,
    organisation: &str,
    name: &str,
) -> anyhow::Result<Option<EventSinkRecord>> {
    let row = sqlx::query_as!(
        Row,
        r#"SELECT organisation, name, id, sink, credential, projects, environments, event_types,
                  mapping, enabled, created_at, created_by, updated_at, updated_by, stream_version
           FROM event_sinks
           WHERE organisation = $1 AND name = $2 AND status = 'active'"#,
        organisation,
        name,
    )
    .fetch_optional(db)
    .await
    .context("get event sink")?;
    Ok(row.map(Into::into))
}

pub async fn get_by_id(
    db: &PgPool,
    organisation: &str,
    id: Uuid,
) -> anyhow::Result<Option<EventSinkRecord>> {
    let row = sqlx::query_as!(
        Row,
        r#"SELECT organisation, name, id, sink, credential, projects, environments, event_types,
                  mapping, enabled, created_at, created_by, updated_at, updated_by, stream_version
           FROM event_sinks
           WHERE organisation = $1 AND id = $2 AND status = 'active'"#,
        organisation,
        id,
    )
    .fetch_optional(db)
    .await
    .context("get event sink by id")?;
    Ok(row.map(Into::into))
}

pub async fn id_in_use(db: &PgPool, id: Uuid) -> anyhow::Result<Option<(String, String)>> {
    let row = sqlx::query!(
        "SELECT organisation, name FROM event_sinks WHERE id = $1",
        id
    )
    .fetch_optional(db)
    .await
    .context("check event sink id")?;
    Ok(row.map(|r| (r.organisation, r.name)))
}

pub async fn list(db: &PgPool, organisation: Option<&str>) -> anyhow::Result<Vec<EventSinkRecord>> {
    let rows = sqlx::query_as!(
        Row,
        r#"SELECT organisation, name, id, sink, credential, projects, environments, event_types,
                  mapping, enabled, created_at, created_by, updated_at, updated_by, stream_version
           FROM event_sinks
           WHERE status = 'active' AND ($1::text IS NULL OR organisation = $1)
           ORDER BY organisation, name"#,
        organisation,
    )
    .fetch_all(db)
    .await
    .context("list event sinks")?;
    Ok(rows.into_iter().map(Into::into).collect())
}

pub async fn credential_uses(
    db: &PgPool,
    organisation: &str,
) -> anyhow::Result<Vec<(String, String)>> {
    let rows = sqlx::query!(
        r#"SELECT name, credential AS "credential!" FROM event_sinks
           WHERE organisation = $1 AND status = 'active' AND credential IS NOT NULL
           ORDER BY name"#,
        organisation,
    )
    .fetch_all(db)
    .await
    .context("find event sinks that use secrets")?;
    Ok(rows.into_iter().map(|r| (r.credential, r.name)).collect())
}
