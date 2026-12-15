//! What a policy-script command can fail with, and the wording its gRPC mapping turns into a
//! status. It lives beside the read model rather than in it: a command error is not a query's
//! concern, and every slice writes this file once.

use forest_domain::policies::script::PolicyScriptError;
use forest_pipeline::PipelineError;
use mire::EventStoreError;

use crate::repositories::organisations::OrganisationError;

#[derive(Debug, thiserror::Error)]
pub enum PolicyScriptsError {
    #[error("{0}")]
    Invalid(String),
    #[error("{0} not found")]
    NotFound(String),
    #[error("the policy script changed while this request ran; retry it")]
    Conflict,
    #[error(transparent)]
    Internal(#[from] anyhow::Error),
}

impl From<EventStoreError> for PolicyScriptsError {
    fn from(e: EventStoreError) -> Self {
        match e {
            EventStoreError::ConcurrencyConflict { .. } => PolicyScriptsError::Conflict,
            e => PolicyScriptsError::Internal(anyhow::Error::new(e)),
        }
    }
}

/// A failed write, in the store's wording. A lost race is `Conflict`, everything else is internal:
/// the one conversion the commands rely on, so no `mod.rs` repeats it.
impl From<PipelineError> for PolicyScriptsError {
    fn from(e: PipelineError) -> Self {
        match e {
            PipelineError::Store(e) => Self::from(e),
            e => Self::Internal(anyhow::Error::new(e)),
        }
    }
}

impl From<OrganisationError> for PolicyScriptsError {
    fn from(e: OrganisationError) -> Self {
        match e {
            OrganisationError::NotFound(name) => Self::NotFound(format!("organisation {name}")),
            OrganisationError::Internal(e) => Self::Internal(e),
        }
    }
}

impl PolicyScriptsError {
    /// A refused command, in the store's wording: a name-based lookup says which name.
    pub fn refused(e: PolicyScriptError, name: &str) -> Self {
        match e {
            PolicyScriptError::NotFound => Self::missing(name),
            PolicyScriptError::Invalid(m) => Self::Invalid(m),
        }
    }

    pub fn missing(name: &str) -> Self {
        Self::NotFound(format!("policy script '{name}'"))
    }

    pub fn missing_version(name: &str, version: u32) -> Self {
        Self::NotFound(format!("version {version} of policy script '{name}'"))
    }
}
