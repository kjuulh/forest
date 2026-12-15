use std::num::NonZeroU64;

use forest_infrastructure::runtime::platform_only::PlatformOnly;
use forest_persistence::repositories::github_pr_observations::{
    self, Hint, RecordError, Recorded, RepositoryScope,
};
use sqlx::PgPool;
use uuid::Uuid;

mod connect;

pub use connect::AUTH;

pub struct RecordGithubPrObservation {
    auth: PlatformOnly,
    pool: PgPool,
    scope: RepositoryScope,
    pr_number: NonZeroU64,
}

impl RecordGithubPrObservation {
    pub fn new(pool: PgPool, scope: RepositoryScope, pr_number: NonZeroU64) -> Self {
        Self {
            auth: AUTH,
            pool,
            scope,
            pr_number,
        }
    }

    async fn handle(
        &self,
        installation_id: NonZeroU64,
        repository_id: NonZeroU64,
        delivery_id: Uuid,
        hint: Hint,
    ) -> Result<bool, Error> {
        if installation_id != self.scope.installation_id
            || repository_id != self.scope.repository_id
            || matches!(hint, Hint::PullRequest { number } if number != self.pr_number)
        {
            return Err(Error::OutsideScope);
        }
        match github_pr_observations::record(&self.pool, &self.scope, delivery_id, hint).await? {
            Recorded::New { .. } => Ok(true),
            Recorded::Duplicate => Ok(false),
            Recorded::UnknownOrganisation => Err(Error::UnknownOrganisation),
        }
    }
}

#[derive(Debug, thiserror::Error)]
enum Error {
    #[error("GitHub observation is outside the configured scope")]
    OutsideScope,
    #[error("GitHub observation tenant no longer exists")]
    UnknownOrganisation,
    #[error(transparent)]
    Store(#[from] RecordError),
}
