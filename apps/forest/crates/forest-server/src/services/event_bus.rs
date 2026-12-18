use std::collections::BTreeMap;

use anyhow::Context;
use forest_infrastructure::ports::org_events::wake_subject;
use sqlx::PgPool;
use uuid::Uuid;

use crate::State;

#[derive(Clone)]
pub struct EventBus {
    db: PgPool,
    nats: async_nats::Client,
}

pub struct EventPayload {
    pub organisation: String,
    pub project: String,
    pub resource_type: &'static str,
    pub action: &'static str,
    pub resource_id: String,
    pub metadata: BTreeMap<String, String>,
}

pub struct RecordedEvent {
    pub sequence: i64,
    pub event_id: Uuid,
}

impl EventBus {
    pub async fn record(
        tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
        event: EventPayload,
    ) -> anyhow::Result<RecordedEvent> {
        let metadata = serde_json::to_value(&event.metadata).context("serialize metadata")?;

        let rec = sqlx::query!(
            r#"INSERT INTO org_events (organisation, project, resource_type, action, resource_id, metadata)
               VALUES ($1, $2, $3, $4, $5, $6)
               RETURNING sequence, event_id"#,
            event.organisation,
            event.project,
            event.resource_type,
            event.action,
            event.resource_id,
            metadata,
        )
        .fetch_one(&mut **tx)
        .await
        .context("insert org_event")?;

        Ok(RecordedEvent {
            sequence: rec.sequence,
            event_id: rec.event_id,
        })
    }

    pub async fn record_standalone(&self, event: EventPayload) -> anyhow::Result<RecordedEvent> {
        let metadata = serde_json::to_value(&event.metadata).context("serialize metadata")?;

        let rec = sqlx::query!(
            r#"INSERT INTO org_events (organisation, project, resource_type, action, resource_id, metadata)
               VALUES ($1, $2, $3, $4, $5, $6)
               RETURNING sequence, event_id"#,
            event.organisation,
            event.project,
            event.resource_type,
            event.action,
            event.resource_id,
            metadata,
        )
        .fetch_one(&self.db)
        .await
        .context("insert org_event")?;

        Ok(RecordedEvent {
            sequence: rec.sequence,
            event_id: rec.event_id,
        })
    }

    pub async fn notify(&self, organisation: &str) {
        let subject = wake_subject(organisation);
        if let Err(e) = self.nats.publish(subject, "".into()).await {
            tracing::warn!("failed to publish org event nudge to NATS: {e}");
        }
    }

    pub async fn emit(&self, event: EventPayload) {
        let org = event.organisation.clone();
        match self.record_standalone(event).await {
            Ok(_) => self.notify(&org).await,
            Err(e) => tracing::warn!("failed to record org event: {e:#}"),
        }
    }
}

pub trait EventBusState {
    fn event_bus(&self) -> EventBus;
}

impl EventBusState for State {
    fn event_bus(&self) -> EventBus {
        EventBus {
            db: self.db.clone(),
            nats: self.nats.clone(),
        }
    }
}
