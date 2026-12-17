//! The `event_sinks` rows the API reads, and the id/credential lookups a write runs first. A
//! missing row never proves a sink is gone, so `get` answers `Option`.

mod error;
mod records;

pub use error::EventSinksError;
pub use records::{EventSinkRecord, Matching};

use std::sync::Arc;

use anyhow::Context;
use async_trait::async_trait;
use sqlx::PgPool;
use uuid::Uuid;

#[async_trait]
pub trait EventSinksReadModel: Send + Sync {
    async fn get(&self, organisation: &str, name: &str) -> anyhow::Result<Option<EventSinkRecord>>;

    async fn get_by_id(
        &self,
        organisation: &str,
        id: Uuid,
    ) -> anyhow::Result<Option<EventSinkRecord>>;

    async fn list(&self, organisation: Option<&str>) -> anyhow::Result<Vec<EventSinkRecord>>;

    /// `(organisation, name)` of the active or deleted sink that holds `id`.
    async fn id_in_use(&self, id: Uuid) -> anyhow::Result<Option<(String, String)>>;

    /// `(credential, sink name)` pairs, for the secret's `used_by` listing.
    async fn credential_uses(&self, organisation: &str) -> anyhow::Result<Vec<(String, String)>>;
}

#[derive(Clone)]
pub struct EventSinks(Arc<dyn EventSinksReadModel>);

impl EventSinks {
    pub fn new(read_model: impl EventSinksReadModel + 'static) -> Self {
        Self(Arc::new(read_model))
    }

    pub async fn get(
        &self,
        organisation: &str,
        name: &str,
    ) -> anyhow::Result<Option<EventSinkRecord>> {
        self.0.get(organisation, name).await
    }

    pub async fn get_by_id(
        &self,
        organisation: &str,
        id: Uuid,
    ) -> anyhow::Result<Option<EventSinkRecord>> {
        self.0.get_by_id(organisation, id).await
    }

    pub async fn list(&self, organisation: Option<&str>) -> anyhow::Result<Vec<EventSinkRecord>> {
        self.0.list(organisation).await
    }

    pub async fn id_in_use(&self, id: Uuid) -> anyhow::Result<Option<(String, String)>> {
        self.0.id_in_use(id).await
    }

    pub async fn credential_uses(
        &self,
        organisation: &str,
    ) -> anyhow::Result<Vec<(String, String)>> {
        self.0.credential_uses(organisation).await
    }
}

pub struct PgEventSinks(PgPool);

impl PgEventSinks {
    pub fn new(pool: PgPool) -> Self {
        Self(pool)
    }
}

#[async_trait]
impl EventSinksReadModel for PgEventSinks {
    async fn get(&self, organisation: &str, name: &str) -> anyhow::Result<Option<EventSinkRecord>> {
        let row = sqlx::query_as!(
            records::Row,
            r#"SELECT organisation, name, id, sink, credential, projects, environments, event_types,
                  mapping, enabled, created_at, created_by, updated_at, updated_by, stream_version
           FROM event_sinks
           WHERE organisation = $1 AND name = $2 AND status = 'active'"#,
            organisation,
            name,
        )
        .fetch_optional(&self.0)
        .await
        .context("get event sink")?;
        Ok(row.map(Into::into))
    }

    async fn get_by_id(
        &self,
        organisation: &str,
        id: Uuid,
    ) -> anyhow::Result<Option<EventSinkRecord>> {
        let row = sqlx::query_as!(
            records::Row,
            r#"SELECT organisation, name, id, sink, credential, projects, environments, event_types,
                  mapping, enabled, created_at, created_by, updated_at, updated_by, stream_version
           FROM event_sinks
           WHERE organisation = $1 AND id = $2 AND status = 'active'"#,
            organisation,
            id,
        )
        .fetch_optional(&self.0)
        .await
        .context("get event sink by id")?;
        Ok(row.map(Into::into))
    }

    async fn list(&self, organisation: Option<&str>) -> anyhow::Result<Vec<EventSinkRecord>> {
        let rows = sqlx::query_as!(
            records::Row,
            r#"SELECT organisation, name, id, sink, credential, projects, environments, event_types,
                  mapping, enabled, created_at, created_by, updated_at, updated_by, stream_version
           FROM event_sinks
           WHERE status = 'active' AND ($1::text IS NULL OR organisation = $1)
           ORDER BY organisation, name"#,
            organisation,
        )
        .fetch_all(&self.0)
        .await
        .context("list event sinks")?;
        Ok(rows.into_iter().map(Into::into).collect())
    }

    async fn id_in_use(&self, id: Uuid) -> anyhow::Result<Option<(String, String)>> {
        let row = sqlx::query!(
            "SELECT organisation, name FROM event_sinks WHERE id = $1",
            id
        )
        .fetch_optional(&self.0)
        .await
        .context("check event sink id")?;
        Ok(row.map(|r| (r.organisation, r.name)))
    }

    async fn credential_uses(&self, organisation: &str) -> anyhow::Result<Vec<(String, String)>> {
        let rows = sqlx::query!(
            r#"SELECT name, credential AS "credential!" FROM event_sinks
           WHERE organisation = $1 AND status = 'active' AND credential IS NOT NULL
           ORDER BY name"#,
            organisation,
        )
        .fetch_all(&self.0)
        .await
        .context("find event sinks that use secrets")?;
        Ok(rows.into_iter().map(|r| (r.credential, r.name)).collect())
    }
}
