//! The `policy_scripts` and `policy_script_versions` rows the API reads. A missing row never proves
//! a policy is gone, so `get` answers `Option`.

mod error;
mod records;

pub use error::PolicyScriptsError;
pub use records::{PolicyScriptRecord, PolicyScriptVersion};

use std::sync::Arc;

use anyhow::Context;
use async_trait::async_trait;
use sqlx::PgPool;

#[async_trait]
pub trait PolicyScriptsReadModel: Send + Sync {
    async fn list(&self, organisation: &str) -> anyhow::Result<Vec<PolicyScriptRecord>>;

    async fn get(
        &self,
        organisation: &str,
        name: &str,
    ) -> anyhow::Result<Option<PolicyScriptRecord>>;

    async fn version(
        &self,
        organisation: &str,
        name: &str,
        version: u32,
    ) -> anyhow::Result<Option<PolicyScriptVersion>>;
}

#[derive(Clone)]
pub struct PolicyScripts(Arc<dyn PolicyScriptsReadModel>);

impl PolicyScripts {
    pub fn new(read_model: impl PolicyScriptsReadModel + 'static) -> Self {
        Self(Arc::new(read_model))
    }

    pub async fn list(&self, organisation: &str) -> anyhow::Result<Vec<PolicyScriptRecord>> {
        self.0.list(organisation).await
    }

    pub async fn get(
        &self,
        organisation: &str,
        name: &str,
    ) -> anyhow::Result<Option<PolicyScriptRecord>> {
        self.0.get(organisation, name).await
    }

    pub async fn version(
        &self,
        organisation: &str,
        name: &str,
        version: u32,
    ) -> anyhow::Result<Option<PolicyScriptVersion>> {
        self.0.version(organisation, name, version).await
    }
}

pub struct PgPolicyScripts(PgPool);

impl PgPolicyScripts {
    pub fn new(pool: PgPool) -> Self {
        Self(pool)
    }
}

#[async_trait]
impl PolicyScriptsReadModel for PgPolicyScripts {
    async fn list(&self, organisation: &str) -> anyhow::Result<Vec<PolicyScriptRecord>> {
        let rows = sqlx::query!(
            r#"SELECT organisation, name, version, hash, status, published_at, published_by,
                      retired_at, retired_by
               FROM policy_scripts WHERE organisation = $1 ORDER BY name"#,
            organisation
        )
        .fetch_all(&self.0)
        .await
        .context("list policy scripts")?;
        Ok(rows
            .into_iter()
            .map(|r| PolicyScriptRecord {
                organisation: r.organisation,
                name: r.name,
                version: r.version as u32,
                hash: r.hash,
                status: r.status,
                published_at: r.published_at,
                published_by: r.published_by,
                retired_at: r.retired_at,
                retired_by: r.retired_by,
            })
            .collect())
    }

    async fn get(
        &self,
        organisation: &str,
        name: &str,
    ) -> anyhow::Result<Option<PolicyScriptRecord>> {
        let row = sqlx::query!(
            r#"SELECT organisation, name, version, hash, status, published_at, published_by,
                      retired_at, retired_by
               FROM policy_scripts WHERE organisation = $1 AND name = $2"#,
            organisation,
            name
        )
        .fetch_optional(&self.0)
        .await
        .context("get policy script")?;
        Ok(row.map(|r| PolicyScriptRecord {
            organisation: r.organisation,
            name: r.name,
            version: r.version as u32,
            hash: r.hash,
            status: r.status,
            published_at: r.published_at,
            published_by: r.published_by,
            retired_at: r.retired_at,
            retired_by: r.retired_by,
        }))
    }

    async fn version(
        &self,
        organisation: &str,
        name: &str,
        version: u32,
    ) -> anyhow::Result<Option<PolicyScriptVersion>> {
        let row = sqlx::query!(
            r#"SELECT version, hash, script, published_at, published_by
               FROM policy_script_versions
               WHERE organisation = $1 AND name = $2 AND version = $3"#,
            organisation,
            name,
            version as i32
        )
        .fetch_optional(&self.0)
        .await
        .context("get policy script version")?;
        Ok(row.map(|r| PolicyScriptVersion {
            version: r.version as u32,
            hash: r.hash,
            script: r.script,
            published_at: r.published_at,
            published_by: r.published_by,
        }))
    }
}
