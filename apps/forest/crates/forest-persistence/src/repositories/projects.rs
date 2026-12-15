//! The rows an organisation's projects are addressed by: their id, from the names an RPC carries.
//!
//! The check a store runs before it writes. One copy, but one error type per store: the same lookup
//! in `release_registry` stays until its own slice.

use std::sync::Arc;

use anyhow::Context;
use async_trait::async_trait;
use sqlx::PgPool;
use uuid::Uuid;

/// The project named by a request does not exist. The payload is the whole sentence a client reads,
/// as `release_registry::get_project_id` produced it: `project not found: organisation/project`.
#[derive(Debug, thiserror::Error)]
pub enum ProjectsError {
    #[error("{0}")]
    NotFound(String),
    #[error(transparent)]
    Internal(#[from] anyhow::Error),
}

#[async_trait]
pub trait ProjectReads: Send + Sync {
    async fn id(&self, organisation: &str, project: &str) -> anyhow::Result<Option<Uuid>>;
}

#[derive(Clone)]
pub struct Projects(Arc<dyn ProjectReads>);

impl Projects {
    pub fn new(reads: impl ProjectReads + 'static) -> Self {
        Self(Arc::new(reads))
    }

    pub async fn id(&self, organisation: &str, project: &str) -> Result<Uuid, ProjectsError> {
        self.0.id(organisation, project).await?.ok_or_else(|| {
            ProjectsError::NotFound(format!("project not found: {organisation}/{project}"))
        })
    }
}

pub struct PgProjects(PgPool);

impl PgProjects {
    pub fn new(pool: PgPool) -> Self {
        Self(pool)
    }
}

#[async_trait]
impl ProjectReads for PgProjects {
    async fn id(&self, organisation: &str, project: &str) -> anyhow::Result<Option<Uuid>> {
        let id = sqlx::query!(
            "SELECT id FROM projects WHERE organisation = $1 AND project = $2",
            organisation,
            project
        )
        .fetch_optional(&self.0)
        .await
        .context("get project id (db)")?
        .map(|rec| rec.id);
        Ok(id)
    }
}
