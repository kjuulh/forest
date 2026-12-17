use anyhow::Context;
use sqlx::PgConnection;
use uuid::Uuid;

use forest_domain::event_sinks::{EventSink, EventSinkEvent};

use super::stream_parts;

/// The single definition of what an event-sink event means for the `event_sinks` read model, run
/// inline in the command transaction.
pub struct EventSinkRows;

impl EventSinkRows {
    /// Guarded by stream version, so replaying an event or applying an older
    /// one never moves a row backwards.
    async fn apply(
        event: &EventSinkEvent,
        stream_id: &str,
        stream_version: i64,
        conn: &mut PgConnection,
    ) -> anyhow::Result<()> {
        let (organisation, name) = stream_parts::<EventSink>(stream_id, "sink")?;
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
}

projection_handler!(EventSinkRows, EventSink, EventSinkEvent);
