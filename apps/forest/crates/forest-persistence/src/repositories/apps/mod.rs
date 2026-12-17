mod records;

pub use records::{AppInfo, AppTokenInfo};

use std::sync::Arc;

use anyhow::Context;
use async_trait::async_trait;
use sqlx::PgPool;
use uuid::Uuid;

#[async_trait]
pub trait AppsReadModel: Send + Sync {
    async fn get(&self, app_id: Uuid) -> anyhow::Result<Option<AppInfo>>;
    async fn list(&self, organisation_id: Uuid) -> anyhow::Result<Vec<AppInfo>>;
    async fn list_tokens(&self, app_id: Uuid) -> anyhow::Result<Vec<AppTokenInfo>>;
    async fn organisation_id(&self, app_id: Uuid) -> anyhow::Result<Option<Uuid>>;
    async fn token_organisation_id(&self, token_id: Uuid) -> anyhow::Result<Option<Uuid>>;
    async fn token_app_id(&self, token_id: Uuid) -> anyhow::Result<Option<Uuid>>;
}

#[derive(Clone)]
pub struct Apps(Arc<dyn AppsReadModel>);

impl Apps {
    pub fn new(read_model: impl AppsReadModel + 'static) -> Self {
        Self(Arc::new(read_model))
    }

    pub async fn get(&self, app_id: Uuid) -> anyhow::Result<Option<AppInfo>> {
        self.0.get(app_id).await
    }

    pub async fn list(&self, organisation_id: Uuid) -> anyhow::Result<Vec<AppInfo>> {
        self.0.list(organisation_id).await
    }

    pub async fn list_tokens(&self, app_id: Uuid) -> anyhow::Result<Vec<AppTokenInfo>> {
        self.0.list_tokens(app_id).await
    }

    pub async fn organisation_id(&self, app_id: Uuid) -> anyhow::Result<Option<Uuid>> {
        self.0.organisation_id(app_id).await
    }

    pub async fn token_organisation_id(&self, token_id: Uuid) -> anyhow::Result<Option<Uuid>> {
        self.0.token_organisation_id(token_id).await
    }

    pub async fn token_app_id(&self, token_id: Uuid) -> anyhow::Result<Option<Uuid>> {
        self.0.token_app_id(token_id).await
    }
}

pub struct PgApps(PgPool);

impl PgApps {
    pub fn new(pool: PgPool) -> Self {
        Self(pool)
    }
}

#[async_trait]
impl AppsReadModel for PgApps {
    async fn get(&self, app_id: Uuid) -> anyhow::Result<Option<AppInfo>> {
        Ok(sqlx::query_as!(
            AppInfo,
            "SELECT id, organisation_id, name, description, permissions, suspended, created_at, updated_at
             FROM apps WHERE id = $1",
            app_id,
        )
        .fetch_optional(&self.0)
        .await?)
    }

    async fn list(&self, organisation_id: Uuid) -> anyhow::Result<Vec<AppInfo>> {
        Ok(sqlx::query_as!(
            AppInfo,
            "SELECT id, organisation_id, name, description, permissions, suspended, created_at, updated_at
             FROM apps WHERE organisation_id = $1 ORDER BY created_at DESC",
            organisation_id,
        )
        .fetch_all(&self.0)
        .await?)
    }

    async fn list_tokens(&self, app_id: Uuid) -> anyhow::Result<Vec<AppTokenInfo>> {
        Ok(sqlx::query_as!(
            AppTokenInfo,
            "SELECT id, name, expires_at, last_used, revoked, created_at
             FROM app_tokens WHERE app_id = $1 ORDER BY created_at DESC",
            app_id,
        )
        .fetch_all(&self.0)
        .await?)
    }

    async fn organisation_id(&self, app_id: Uuid) -> anyhow::Result<Option<Uuid>> {
        Ok(
            sqlx::query_scalar!("SELECT organisation_id FROM apps WHERE id = $1", app_id)
                .fetch_optional(&self.0)
                .await?,
        )
    }

    async fn token_organisation_id(&self, token_id: Uuid) -> anyhow::Result<Option<Uuid>> {
        Ok(sqlx::query_scalar!(
            "SELECT a.organisation_id FROM app_tokens t JOIN apps a ON a.id = t.app_id WHERE t.id = $1",
            token_id
        )
        .fetch_optional(&self.0)
        .await?)
    }

    async fn token_app_id(&self, token_id: Uuid) -> anyhow::Result<Option<Uuid>> {
        sqlx::query_scalar!("SELECT app_id FROM app_tokens WHERE id = $1", token_id,)
            .fetch_optional(&self.0)
            .await
            .context("lookup token")
    }
}
