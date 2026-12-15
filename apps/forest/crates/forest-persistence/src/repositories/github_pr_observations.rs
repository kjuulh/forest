//! Records value-free PR invalidations on Forest's existing organisation event
//! feed. The ingress adapter must derive the tenant from an authorised binding
//! and check repository consent before calling this store.

use std::num::NonZeroU64;

use serde_json::json;
use sqlx::PgPool;
use uuid::Uuid;

pub const RESOURCE_TYPE: &str = "github_pr_observation";

pub struct RepositoryScope {
    pub organisation_id: Uuid,
    pub installation_id: NonZeroU64,
    pub repository_id: NonZeroU64,
}

pub enum Hint {
    PullRequest { number: NonZeroU64 },
    BranchMoved,
    ValidationFinished { check_run_id: NonZeroU64 },
    CheckRerequested { check_run_id: NonZeroU64 },
}

impl Hint {
    fn fields(self) -> (&'static str, Option<NonZeroU64>) {
        match self {
            Self::PullRequest { number } => ("pull_request", Some(number)),
            Self::BranchMoved => ("branch_moved", None),
            Self::ValidationFinished { check_run_id } => {
                ("validation_finished", Some(check_run_id))
            }
            Self::CheckRerequested { check_run_id } => ("check_rerequested", Some(check_run_id)),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Recorded {
    New { sequence: i64 },
    Duplicate,
    UnknownOrganisation,
}

#[derive(Debug, thiserror::Error)]
pub enum RecordError {
    #[error("invalid GitHub observation identity")]
    InvalidIdentity,
    #[error("could not record GitHub observation")]
    Database(#[from] sqlx::Error),
}

/// One statement commits both the delivery receipt and the subscription event.
/// A concurrent retry cannot publish a second event. A caller may notify the
/// existing event bus after `New`; polling remains the delivery backstop.
pub async fn record(
    pool: &PgPool,
    scope: &RepositoryScope,
    delivery_id: Uuid,
    hint: Hint,
) -> Result<Recorded, RecordError> {
    if delivery_id.is_nil() {
        return Err(RecordError::InvalidIdentity);
    }
    let installation_id =
        i64::try_from(scope.installation_id.get()).map_err(|_| RecordError::InvalidIdentity)?;
    let repository_id =
        i64::try_from(scope.repository_id.get()).map_err(|_| RecordError::InvalidIdentity)?;
    let (action, subject) = hint.fields();
    let metadata = json!({
        "installation_id": scope.installation_id.to_string(),
        "repository_id": scope.repository_id.to_string(),
    });
    let resource_id = subject.map(|id| id.to_string()).unwrap_or_default();
    let (exists, sequence): (bool, Option<i64>) = sqlx::query_as(
        "WITH tenant AS (SELECT id, name FROM organisations WHERE id = $1),
              accepted AS (
                  INSERT INTO forest_github_pr_observations
                       (organisation_id, installation_id, repository_id, delivery_id)
                  SELECT id, $2, $3, $4 FROM tenant
                  ON CONFLICT DO NOTHING
                  RETURNING organisation_id
              ), announced AS (
                  INSERT INTO org_events (organisation, resource_type, action, resource_id, metadata)
                  SELECT tenant.name, $5, $6, $7, $8
                  FROM accepted JOIN tenant ON tenant.id = accepted.organisation_id
                  RETURNING sequence
              )
         SELECT EXISTS (SELECT 1 FROM tenant), (SELECT sequence FROM announced)",
    )
    .bind(scope.organisation_id)
    .bind(installation_id)
    .bind(repository_id)
    .bind(delivery_id)
    .bind(RESOURCE_TYPE)
    .bind(action)
    .bind(resource_id)
    .bind(metadata)
    .fetch_one(pool)
    .await?;
    Ok(match (exists, sequence) {
        (_, Some(sequence)) => Recorded::New { sequence },
        (true, None) => Recorded::Duplicate,
        (false, None) => Recorded::UnknownOrganisation,
    })
}

#[cfg(test)]
mod tests;
