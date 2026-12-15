//! What a trigger command can fail with, and the conversions its feature leans on. It lives beside
//! the read model rather than in it: a command error is not a query's concern, and every slice
//! writes this file once.

use forest_domain::triggers::TriggerError;
use forest_pipeline::PipelineError;
use mire::EventStoreError;

use crate::repositories::projects::ProjectsError;

#[derive(Debug, thiserror::Error)]
pub enum TriggersError {
    /// The project the RPC named does not exist. The payload is the sentence the store already
    /// produced, because a client reads it as the status message.
    #[error("{0}")]
    MissingProject(String),
    /// Resolving the project the RPC named failed, which is its own step with its own operation: the
    /// legacy handler wrapped it in `resolve project`, not in the operation it preceded.
    #[error(transparent)]
    ResolveProject(anyhow::Error),
    /// The domain refused the command.
    #[error(transparent)]
    Refused(#[from] TriggerError),
    #[error(transparent)]
    Internal(#[from] anyhow::Error),
}

impl From<ProjectsError> for TriggersError {
    fn from(e: ProjectsError) -> Self {
        match e {
            ProjectsError::NotFound(missing) => Self::MissingProject(missing),
            ProjectsError::Internal(e) => Self::ResolveProject(e),
        }
    }
}

/// A lost race is not a conflict a trigger client retries: it arrives as the store failure it is,
/// which is what the legacy store did with mire's error.
impl From<EventStoreError> for TriggersError {
    fn from(e: EventStoreError) -> Self {
        Self::Internal(anyhow::Error::new(e))
    }
}

impl From<PipelineError> for TriggersError {
    fn from(e: PipelineError) -> Self {
        match e {
            PipelineError::Store(e) => Self::from(e),
            PipelineError::Project(e) => Self::Internal(e),
        }
    }
}
