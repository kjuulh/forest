use std::sync::Arc;

use anyhow::Context;
use async_trait::async_trait;
use sqlx::PgPool;
use uuid::Uuid;

pub struct StoredEvent {
    pub id: Uuid,
    pub event_type: String,
    pub schema: String,
    pub organisation: String,
    pub project: String,
    pub occurred_at: chrono::DateTime<chrono::Utc>,
    pub payload: serde_json::Value,
}

#[async_trait]
pub trait IntegrationEventReadModel: Send + Sync {
    async fn list_recent(
        &self,
        organisation: &str,
        project: Option<&str>,
        limit: i64,
    ) -> anyhow::Result<Vec<StoredEvent>>;
}

#[derive(Clone)]
pub struct IntegrationEventReads(Arc<dyn IntegrationEventReadModel>);

impl IntegrationEventReads {
    pub fn new(read_model: impl IntegrationEventReadModel + 'static) -> Self {
        Self(Arc::new(read_model))
    }

    pub async fn list_recent(
        &self,
        organisation: &str,
        project: Option<&str>,
        limit: i64,
    ) -> anyhow::Result<Vec<StoredEvent>> {
        self.0.list_recent(organisation, project, limit).await
    }
}

pub struct PgIntegrationEventReads(PgPool);

impl PgIntegrationEventReads {
    pub fn new(db: PgPool) -> Self {
        Self(db)
    }
}

#[async_trait]
impl IntegrationEventReadModel for PgIntegrationEventReads {
    async fn list_recent(
        &self,
        organisation: &str,
        project: Option<&str>,
        limit: i64,
    ) -> anyhow::Result<Vec<StoredEvent>> {
        sqlx::query_as!(
            StoredEvent,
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
        .fetch_all(&self.0)
        .await
        .context("list integration events")
    }
}
