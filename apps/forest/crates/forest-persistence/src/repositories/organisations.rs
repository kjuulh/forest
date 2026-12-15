use std::sync::Arc;

use anyhow::Context;
use async_trait::async_trait;
use sqlx::PgPool;

/// The organisation named by a write does not exist. The payload is the name itself, so the message
/// reads as one sentence wherever it is shown.
#[derive(Debug, thiserror::Error)]
pub enum OrganisationError {
    #[error("organisation {0} not found")]
    NotFound(String),
    #[error(transparent)]
    Internal(#[from] anyhow::Error),
}

#[async_trait]
pub trait OrganisationReads: Send + Sync {
    /// Whether an organisation by that name exists.
    async fn exists(&self, organisation: &str) -> anyhow::Result<bool>;
}

/// The existence check a store runs before it writes. One copy, but one error type per store: the
/// copies in `secrets.rs` and `event_sinks.rs` stay until their own slices.
#[derive(Clone)]
pub struct Organisations(Arc<dyn OrganisationReads>);

impl Organisations {
    pub fn new(reads: impl OrganisationReads + 'static) -> Self {
        Self(Arc::new(reads))
    }

    pub async fn ensure(&self, organisation: &str) -> Result<(), OrganisationError> {
        if self.0.exists(organisation).await? {
            Ok(())
        } else {
            Err(OrganisationError::NotFound(organisation.to_string()))
        }
    }
}

pub struct PgOrganisations(PgPool);

impl PgOrganisations {
    pub fn new(pool: PgPool) -> Self {
        Self(pool)
    }
}

#[async_trait]
impl OrganisationReads for PgOrganisations {
    async fn exists(&self, organisation: &str) -> anyhow::Result<bool> {
        let exists = sqlx::query_scalar!(
            r#"SELECT EXISTS (SELECT 1 FROM organisations WHERE name = $1) AS "exists!""#,
            organisation
        )
        .fetch_one(&self.0)
        .await
        .context("check organisation")?;
        Ok(exists)
    }
}
