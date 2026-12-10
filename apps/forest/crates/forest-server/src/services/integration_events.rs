use std::time::Duration;

use anyhow::Context;
use chrono::Utc;
use futures::StreamExt;
use mire::{AggregateRoot, Command, EventStore};
use notmad::{Component, ComponentInfo, MadError};
use serde_json::{Value, json};
use sqlx::{PgConnection, PgPool};
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

use super::change_evidence::ChangeEvidence;
pub use crate::domains::release_integration::SCHEMA_V1;
use crate::domains::release_integration::{
    Outcome, ReleaseContext, ReleaseIntegration, ReleaseIntegrationCommand, ReleaseIntegrationEvent,
};

pub const ORG_EVENT_RESOURCE_TYPE: &str = "integration_event";

#[derive(Clone)]
pub struct IntegrationEvents {
    db: PgPool,
    events: EventStore,
}

impl IntegrationEvents {
    pub fn new(db: PgPool, events: EventStore) -> Self {
        Self { db, events }
    }

    pub async fn record_evidence(
        &self,
        release_id: Uuid,
        evidence: ChangeEvidence,
    ) -> anyhow::Result<()> {
        let root = self.load(release_id).await?;
        let events = ReleaseIntegrationCommand::RecordEvidence {
            evidence,
            at: Utc::now(),
        }
        .handle(&root.state)
        .unwrap_or_else(|never| match never {});
        self.commit(release_id, root, events).await
    }

    /// Records the deployment event of a finished release if its evidence is
    /// a rollout and none is recorded yet. Returns whether one was recorded.
    /// Safe to call repeatedly and from several replicas.
    pub async fn record_outcome(&self, release_id: Uuid) -> anyhow::Result<bool> {
        let Some(context) = load_context(&self.db, release_id).await? else {
            return Ok(false);
        };
        let root = self.load(release_id).await?;
        let events = ReleaseIntegrationCommand::RecordOutcome {
            context: Box::new(context),
        }
        .handle(&root.state)
        .unwrap_or_else(|never| match never {});
        let recorded = !events.is_empty();
        match self.commit(release_id, root, events).await {
            Ok(()) => Ok(recorded),
            Err(e) if is_conflict(&e) => Ok(false),
            Err(e) => Err(e),
        }
    }

    pub async fn record_pending(&self) -> anyhow::Result<usize> {
        let pending = sqlx::query_scalar!(
            r#"SELECT ri.release_id
               FROM release_integrations ri
               JOIN release_states rs ON rs.release_id = ri.release_id
               WHERE ri.evidence_kind = 'rollout' AND ri.recorded_event IS NULL
                 AND rs.status IN ('SUCCEEDED', 'FAILED')
               LIMIT 500"#
        )
        .fetch_all(&self.db)
        .await
        .context("find releases with unrecorded outcomes")?;

        let mut recorded = 0;
        for release_id in pending {
            match self.record_outcome(release_id).await {
                Ok(true) => recorded += 1,
                Ok(false) => {}
                Err(e) => {
                    tracing::error!(%release_id, "could not record the integration event: {e:#}")
                }
            }
        }
        Ok(recorded)
    }

    async fn load(&self, release_id: Uuid) -> anyhow::Result<AggregateRoot<ReleaseIntegration>> {
        Ok(self
            .events
            .load_or_default::<ReleaseIntegration>(&release_id.to_string())
            .await?)
    }

    async fn commit(
        &self,
        release_id: Uuid,
        mut root: AggregateRoot<ReleaseIntegration>,
        events: Vec<ReleaseIntegrationEvent>,
    ) -> anyhow::Result<()> {
        if events.is_empty() {
            return Ok(());
        }
        let base = root.version;
        root.record_many(events.clone());
        let mut scope = self.events.begin_transaction().await?;
        scope.save(&mut root).await?;
        for (offset, event) in events.iter().enumerate() {
            apply_release_integration(
                release_id,
                base + 1 + offset as i64,
                event,
                &mut **scope.tx(),
            )
            .await?;
        }
        scope.commit().await?;
        Ok(())
    }
}

fn is_conflict(e: &anyhow::Error) -> bool {
    matches!(
        e.downcast_ref::<mire::EventStoreError>(),
        Some(mire::EventStoreError::ConcurrencyConflict { .. })
    )
}

/// The single definition of what a release-integration event means for the
/// read models. Guarded by stream version; the org-event announcement is
/// written only when the integration event row is new, so a replay never
/// announces twice.
pub async fn apply_release_integration(
    release_id: Uuid,
    stream_version: i64,
    event: &ReleaseIntegrationEvent,
    conn: &mut PgConnection,
) -> anyhow::Result<()> {
    match event {
        ReleaseIntegrationEvent::EvidenceRecorded { kind, .. } => {
            sqlx::query!(
                r#"INSERT INTO release_integrations (release_id, evidence_kind, stream_version)
                   VALUES ($1, $2, $3)
                   ON CONFLICT (release_id) DO UPDATE SET
                       evidence_kind = EXCLUDED.evidence_kind,
                       stream_version = EXCLUDED.stream_version
                   WHERE release_integrations.stream_version < EXCLUDED.stream_version"#,
                release_id,
                kind.as_str(),
                stream_version,
            )
            .execute(&mut *conn)
            .await
            .context("project release evidence")?;
        }
        ReleaseIntegrationEvent::DeploymentRecorded {
            event_id,
            event_type,
            payload,
            occurred_at,
        } => {
            sqlx::query!(
                r#"UPDATE release_integrations SET recorded_event = $2, stream_version = $3
                   WHERE release_id = $1 AND stream_version < $3"#,
                release_id,
                event_type,
                stream_version,
            )
            .execute(&mut *conn)
            .await
            .context("project recorded outcome")?;

            let organisation = payload["organisation"].as_str().unwrap_or_default();
            let project = payload["project"].as_str().unwrap_or_default();
            let inserted = sqlx::query_scalar!(
                r#"INSERT INTO integration_events
                       (id, organisation, project, release_id, event_type, schema, payload, occurred_at)
                   VALUES ($1, $2, $3, $4, $5, $6, $7, $8)
                   ON CONFLICT DO NOTHING
                   RETURNING id"#,
                event_id,
                organisation,
                project,
                release_id,
                event_type,
                SCHEMA_V1,
                payload,
                occurred_at,
            )
            .fetch_optional(&mut *conn)
            .await
            .context("project integration event")?;

            if inserted.is_some() {
                sqlx::query!(
                    r#"INSERT INTO org_events (organisation, project, resource_type, action, resource_id, metadata)
                       VALUES ($1, $2, $3, $4, $5, $6)"#,
                    organisation,
                    project,
                    ORG_EVENT_RESOURCE_TYPE,
                    event_type,
                    event_id.to_string(),
                    json!({
                        "event_id": event_id.to_string(),
                        "schema": SCHEMA_V1,
                        "payload": payload.to_string(),
                    }),
                )
                .execute(&mut *conn)
                .await
                .context("announce integration event")?;
            }
        }
    }
    Ok(())
}

async fn load_context(db: &PgPool, release_id: Uuid) -> anyhow::Result<Option<ReleaseContext>> {
    let row = sqlx::query!(
        r#"
            SELECT
                rs.mode, rs.status, rs.release_intent_id, rs.artifact_id, rs.error_message,
                rs.started_at, rs.completed_at,
                p.organisation, p.project,
                d.name AS destination_name, d.environment,
                d.type_organisation, d.type_name, d.type_version,
                a.slug AS "slug?", a.ref AS "reference?", a.source AS "source?"
            FROM release_states rs
            JOIN projects p ON p.id = rs.project_id
            JOIN destinations d ON d.id = rs.destination_id
            LEFT JOIN LATERAL (
                SELECT slug, ref, source FROM annotations
                WHERE artifact_id = rs.artifact_id
                ORDER BY created DESC LIMIT 1
            ) a ON true
            WHERE rs.release_id = $1
        "#,
        release_id,
    )
    .fetch_optional(db)
    .await
    .context("load release for integration event")?;

    let Some(row) = row else { return Ok(None) };
    let outcome = match row.status.as_str() {
        "SUCCEEDED" => Outcome::Succeeded,
        "FAILED" => Outcome::Failed,
        _ => return Ok(None),
    };
    let Some(completed_at) = row.completed_at else {
        return Ok(None);
    };

    Ok(Some(ReleaseContext {
        release_id,
        intent_id: row.release_intent_id,
        artifact_id: row.artifact_id,
        deploy_mode: row.mode == "deploy",
        outcome,
        organisation: row.organisation,
        project: row.project,
        environment: row.environment,
        destination_name: row.destination_name,
        destination_type: format!(
            "{}/{}@{}",
            row.type_organisation, row.type_name, row.type_version
        ),
        slug: row.slug,
        started_at: row.started_at,
        completed_at,
        error: row.error_message,
        reference: row.reference.unwrap_or(Value::Null),
        source: row.source.unwrap_or(Value::Null),
    }))
}

/// Records integration events for finished rollouts. It wakes on release
/// status messages and polls as the backstop, so an outcome is recorded even
/// when a message is lost or a replica stops mid-release.
pub struct IntegrationEventRecorder {
    service: IntegrationEvents,
    nats: async_nats::Client,
    poll: Duration,
}

impl IntegrationEventRecorder {
    pub fn new(service: IntegrationEvents, nats: async_nats::Client) -> Self {
        Self {
            service,
            nats,
            poll: Duration::from_secs(30),
        }
    }

    async fn record(&self) {
        match self.service.record_pending().await {
            Ok(0) => {}
            Ok(n) => tracing::info!(recorded = n, "recorded integration events"),
            Err(e) => tracing::error!("recording integration events failed: {e:#}"),
        }
    }
}

impl Component for IntegrationEventRecorder {
    fn info(&self) -> ComponentInfo {
        "forest-server/integration-event-recorder".into()
    }

    async fn run(&self, cancellation_token: CancellationToken) -> Result<(), MadError> {
        let mut wakes = match self.nats.subscribe("forest.release.status.>").await {
            Ok(sub) => Some(sub),
            Err(e) => {
                tracing::warn!("integration events fall back to polling only: {e}");
                None
            }
        };
        let mut interval = tokio::time::interval(self.poll);
        interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);

        loop {
            tokio::select! {
                _ = cancellation_token.cancelled() => break,
                _ = interval.tick() => self.record().await,
                Some(_) = async {
                    match wakes.as_mut() {
                        Some(w) => w.next().await,
                        None => std::future::pending().await,
                    }
                } => self.record().await,
            }
        }
        Ok(())
    }
}

pub struct StoredEvent {
    pub id: Uuid,
    pub event_type: String,
    pub schema: String,
    pub organisation: String,
    pub project: String,
    pub occurred_at: chrono::DateTime<chrono::Utc>,
    pub payload: Value,
}

pub async fn list_recent(
    db: &PgPool,
    organisation: &str,
    project: Option<&str>,
    limit: i64,
) -> anyhow::Result<Vec<StoredEvent>> {
    let rows = sqlx::query!(
        r#"
            SELECT id, event_type, schema, organisation, project, occurred_at, payload
            FROM integration_events
            WHERE organisation = $1 AND ($2::text IS NULL OR project = $2)
            ORDER BY created_at DESC
            LIMIT $3
        "#,
        organisation,
        project,
        limit,
    )
    .fetch_all(db)
    .await
    .context("list integration events")?;

    Ok(rows
        .into_iter()
        .map(|r| StoredEvent {
            id: r.id,
            event_type: r.event_type,
            schema: r.schema,
            organisation: r.organisation,
            project: r.project,
            occurred_at: r.occurred_at,
            payload: r.payload,
        })
        .collect())
}
