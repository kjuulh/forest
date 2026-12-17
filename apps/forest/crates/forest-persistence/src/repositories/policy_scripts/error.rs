//! What a policy-script command can fail with, and the wording its gRPC mapping turns into a
//! status. It lives beside the read model rather than in it: a command error is not a query's
//! concern, and every slice writes this file once.

use forest_domain::policies::script::PolicyScriptError;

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

command_error_conversions!(PolicyScriptsError);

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
