use std::sync::Arc;

use anyhow::Context;
use async_trait::async_trait;
use sqlx::PgPool;
use uuid::Uuid;

mod records;

pub use records::PolicyRecord;

#[async_trait]
pub trait PolicyReads: Send + Sync {
    async fn list(&self, project_id: &Uuid) -> anyhow::Result<Vec<PolicyRecord>>;
    async fn get_by_name(
        &self,
        project_id: &Uuid,
        name: &str,
    ) -> anyhow::Result<Option<PolicyRecord>>;
}

#[derive(Clone)]
pub struct Policies(Arc<dyn PolicyReads>);

impl Policies {
    pub fn new(reads: impl PolicyReads + 'static) -> Self {
        Self(Arc::new(reads))
    }

    pub async fn list(&self, project_id: &Uuid) -> anyhow::Result<Vec<PolicyRecord>> {
        self.0.list(project_id).await
    }

    pub async fn get_by_name(
        &self,
        project_id: &Uuid,
        name: &str,
    ) -> anyhow::Result<Option<PolicyRecord>> {
        self.0.get_by_name(project_id, name).await
    }
}

pub struct PgPolicies(PgPool);

impl PgPolicies {
    pub fn new(pool: PgPool) -> Self {
        Self(pool)
    }
}

#[async_trait]
impl PolicyReads for PgPolicies {
    async fn list(&self, project_id: &Uuid) -> anyhow::Result<Vec<PolicyRecord>> {
        let recs = sqlx::query_as!(
            PolicyRecord,
            r#"SELECT id, project_id, name, enabled, policy_type, config, created_at, updated_at
            FROM policies
            WHERE project_id = $1
            ORDER BY name"#,
            project_id,
        )
        .fetch_all(&self.0)
        .await
        .context("list policies")?;

        Ok(recs)
    }

    async fn get_by_name(
        &self,
        project_id: &Uuid,
        name: &str,
    ) -> anyhow::Result<Option<PolicyRecord>> {
        let rec = sqlx::query_as!(
            PolicyRecord,
            r#"SELECT id, project_id, name, enabled, policy_type, config, created_at, updated_at
            FROM policies
            WHERE project_id = $1 AND name = $2"#,
            project_id,
            name,
        )
        .fetch_optional(&self.0)
        .await
        .context("get policy by name")?;

        Ok(rec)
    }
}
