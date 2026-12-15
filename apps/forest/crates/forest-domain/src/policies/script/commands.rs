use chrono::{DateTime, Utc};

use super::{MAX_VERSIONS, PolicyScript, PolicyScriptEvent, PolicyScriptStatus, is_valid_name};

#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum PolicyScriptError {
    #[error("the policy script does not exist")]
    NotFound,
    #[error("{0}")]
    Invalid(String),
}

pub enum PolicyScriptCommand {
    Publish {
        organisation: String,
        name: String,
        script: String,
        by: String,
        at: DateTime<Utc>,
    },
    Retire {
        by: String,
        at: DateTime<Utc>,
    },
}

impl mire::Command for PolicyScriptCommand {
    type Aggregate = PolicyScript;
    type Error = PolicyScriptError;
    type Events = Vec<PolicyScriptEvent>;

    fn handle(self, current: &PolicyScript) -> Result<Self::Events, Self::Error> {
        match self {
            PolicyScriptCommand::Publish {
                organisation,
                name,
                script,
                by,
                at,
            } => {
                if !is_valid_name(&name) {
                    return Err(PolicyScriptError::Invalid(
                        "a policy name is 1-63 characters of a-z, 0-9 and '-', starting with a \
                         letter or digit"
                            .into(),
                    ));
                }
                let compiled =
                    forest_policy::compile(&name, &script, &forest_policy::Limits::default())
                        .map_err(|e| PolicyScriptError::Invalid(e.to_string()))?;
                if current.status == PolicyScriptStatus::Active && current.hash == compiled.hash {
                    return Ok(vec![]);
                }
                if current.version >= MAX_VERSIONS {
                    return Err(PolicyScriptError::Invalid(format!(
                        "`{name}` has {MAX_VERSIONS} versions, the limit; publish it under a new \
                         name and retire this one"
                    )));
                }
                Ok(vec![PolicyScriptEvent::Published {
                    organisation,
                    name,
                    version: current.version + 1,
                    hash: compiled.hash,
                    script,
                    published_by: by,
                    at,
                }])
            }
            PolicyScriptCommand::Retire { by, at } => match current.status {
                PolicyScriptStatus::NonExistent => Err(PolicyScriptError::NotFound),
                PolicyScriptStatus::Retired => Ok(vec![]),
                PolicyScriptStatus::Active => Ok(vec![PolicyScriptEvent::Retired {
                    version: current.version,
                    retired_by: by,
                    at,
                }]),
            },
        }
    }
}
