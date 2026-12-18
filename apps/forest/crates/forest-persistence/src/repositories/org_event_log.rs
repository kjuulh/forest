use std::sync::Arc;

use anyhow::Context;
use async_trait::async_trait;
use sqlx::PgPool;
use uuid::Uuid;

pub struct OrgEventRow {
    pub sequence: i64,
    pub event_id: Uuid,
    pub organisation: String,
    pub project: String,
    pub resource_type: String,
    pub action: String,
    pub resource_id: String,
    pub metadata: serde_json::Value,
    pub created_at: chrono::DateTime<chrono::Utc>,
}

pub struct OrgEventFilter {
    pub organisation: String,
    pub project: Option<String>,
    pub resource_types: Vec<String>,
    pub actions: Vec<String>,
}

#[async_trait]
pub trait OrgEventReadModel: Send + Sync {
    async fn fetch_since(
        &self,
        filter: &OrgEventFilter,
        since_sequence: i64,
        limit: i64,
    ) -> anyhow::Result<Vec<OrgEventRow>>;
    async fn max_sequence(&self, organisation: &str) -> anyhow::Result<i64>;
}

#[derive(Clone)]
pub struct OrgEventLog(Arc<dyn OrgEventReadModel>);

impl OrgEventLog {
    pub fn new(read_model: impl OrgEventReadModel + 'static) -> Self {
        Self(Arc::new(read_model))
    }

    pub async fn fetch_since(
        &self,
        filter: &OrgEventFilter,
        since_sequence: i64,
        limit: i64,
    ) -> anyhow::Result<Vec<OrgEventRow>> {
        self.0.fetch_since(filter, since_sequence, limit).await
    }

    pub async fn max_sequence(&self, organisation: &str) -> anyhow::Result<i64> {
        self.0.max_sequence(organisation).await
    }
}

pub struct PgOrgEventLog(PgPool);

impl PgOrgEventLog {
    pub fn new(db: PgPool) -> Self {
        Self(db)
    }
}

#[async_trait]
impl OrgEventReadModel for PgOrgEventLog {
    async fn fetch_since(
        &self,
        filter: &OrgEventFilter,
        since_sequence: i64,
        limit: i64,
    ) -> anyhow::Result<Vec<OrgEventRow>> {
        sqlx::query_as!(
            OrgEventRow,
            r#"SELECT sequence, event_id, organisation, project, resource_type, action,
                      resource_id, metadata, created_at
               FROM org_events
               WHERE organisation = $1
                 AND sequence > $2
                 AND ($3::text IS NULL OR project = $3)
                 AND ($4::text[] IS NULL OR resource_type = ANY($4))
                 AND ($5::text[] IS NULL OR action = ANY($5))
               ORDER BY sequence ASC
               LIMIT $6"#,
            filter.organisation,
            since_sequence,
            filter.project.as_deref(),
            if filter.resource_types.is_empty() {
                None
            } else {
                Some(filter.resource_types.as_slice())
            } as Option<&[String]>,
            if filter.actions.is_empty() {
                None
            } else {
                Some(filter.actions.as_slice())
            } as Option<&[String]>,
            limit,
        )
        .fetch_all(&self.0)
        .await
        .context("fetch org events")
    }

    async fn max_sequence(&self, organisation: &str) -> anyhow::Result<i64> {
        let row = sqlx::query_scalar!(
            "SELECT COALESCE(MAX(sequence), 0) FROM org_events WHERE organisation = $1",
            organisation,
        )
        .fetch_one(&self.0)
        .await
        .context("fetch max sequence")?;

        Ok(row.unwrap_or(0))
    }
}
