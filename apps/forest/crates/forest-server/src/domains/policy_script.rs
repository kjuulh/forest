use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

/// One organisation release-decision policy. Each publish carries the whole
/// script so any past version can explain the evaluation that used it. The
/// stream is bounded instead of snapshotted: at most [`MAX_VERSIONS`]
/// publishes of at most 32 KiB, so a replay reads under 7 MB.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, mire::EventData)]
#[serde(tag = "type", rename_all = "snake_case")]
#[mire(entity = "forest-policy-script")]
pub enum PolicyScriptEvent {
    Published {
        organisation: String,
        name: String,
        version: u32,
        hash: String,
        script: String,
        published_by: String,
        at: DateTime<Utc>,
    },
    Retired {
        version: u32,
        retired_by: String,
        at: DateTime<Utc>,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum PolicyScriptStatus {
    #[default]
    NonExistent,
    Active,
    Retired,
}

#[derive(Debug, Default, Clone)]
pub struct PolicyScript {
    pub status: PolicyScriptStatus,
    pub version: u32,
    pub hash: String,
}

impl mire::Aggregate for PolicyScript {
    type Event = PolicyScriptEvent;

    fn stream_category() -> &'static str {
        "forest-policy-script"
    }

    fn apply(&mut self, event: &PolicyScriptEvent) {
        match event {
            PolicyScriptEvent::Published { version, hash, .. } => {
                self.status = PolicyScriptStatus::Active;
                self.version = *version;
                self.hash = hash.clone();
            }
            PolicyScriptEvent::Retired { .. } => self.status = PolicyScriptStatus::Retired,
        }
    }
}

/// Organisation names and policy names both exclude '/', so the id is
/// injective.
pub const MAX_VERSIONS: u32 = 200;

pub fn stream_id(organisation: &str, name: &str) -> String {
    format!("{organisation}/{name}")
}

pub fn is_valid_name(name: &str) -> bool {
    let bytes = name.as_bytes();
    !bytes.is_empty()
        && bytes.len() <= 63
        && (bytes[0].is_ascii_lowercase() || bytes[0].is_ascii_digit())
        && bytes
            .iter()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || *b == b'-')
}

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

#[cfg(test)]
#[path = "policy_script_tests.rs"]
mod tests;
