use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

/// One organisation secret's lifecycle. Events never carry the value or any
/// key material: the sealed value lives in `org_secret_values`, which a delete
/// or re-seal overwrites. The stream stays short (a few sets and a re-seal a
/// quarter), so it has no snapshot.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, mire::EventData)]
#[serde(tag = "type", rename_all = "snake_case")]
#[mire(entity = "forest-org-secret")]
pub enum OrgSecretEvent {
    Set {
        organisation: String,
        name: String,
        version: i64,
        set_by: String,
        at: DateTime<Utc>,
    },
    Resealed {
        version: i64,
        key_provider: String,
        key_ref: String,
        at: DateTime<Utc>,
    },
    Deleted {
        version: i64,
        deleted_by: String,
        at: DateTime<Utc>,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum OrgSecretStatus {
    #[default]
    NonExistent,
    Active,
    Deleted,
}

#[derive(Debug, Default)]
pub struct OrgSecret {
    pub status: OrgSecretStatus,
    pub version: i64,
}

impl mire::Aggregate for OrgSecret {
    type Event = OrgSecretEvent;

    fn stream_category() -> &'static str {
        "forest-org-secret"
    }

    fn apply(&mut self, event: &OrgSecretEvent) {
        match event {
            OrgSecretEvent::Set { version, .. } => {
                self.status = OrgSecretStatus::Active;
                self.version = *version;
            }
            OrgSecretEvent::Resealed { .. } => {}
            OrgSecretEvent::Deleted { .. } => self.status = OrgSecretStatus::Deleted,
        }
    }
}

/// Organisation names and secret names both exclude '/', so the id is
/// injective.
pub fn stream_id(organisation: &str, name: &str) -> String {
    format!("{organisation}/{name}")
}

#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum OrgSecretError {
    #[error("the secret does not exist")]
    NotFound,
}

pub enum OrgSecretCommand {
    Set {
        organisation: String,
        name: String,
        set_by: String,
        at: DateTime<Utc>,
    },
    Reseal {
        key_provider: String,
        key_ref: String,
        at: DateTime<Utc>,
    },
    Delete {
        deleted_by: String,
        at: DateTime<Utc>,
    },
}

impl mire::Command for OrgSecretCommand {
    type Aggregate = OrgSecret;
    type Error = OrgSecretError;
    type Events = Vec<OrgSecretEvent>;

    fn handle(self, secret: &OrgSecret) -> Result<Self::Events, Self::Error> {
        match self {
            OrgSecretCommand::Set {
                organisation,
                name,
                set_by,
                at,
            } => Ok(vec![OrgSecretEvent::Set {
                organisation,
                name,
                version: secret.version + 1,
                set_by,
                at,
            }]),
            OrgSecretCommand::Reseal {
                key_provider,
                key_ref,
                at,
            } => match secret.status {
                OrgSecretStatus::Active => Ok(vec![OrgSecretEvent::Resealed {
                    version: secret.version,
                    key_provider,
                    key_ref,
                    at,
                }]),
                _ => Err(OrgSecretError::NotFound),
            },
            OrgSecretCommand::Delete { deleted_by, at } => match secret.status {
                OrgSecretStatus::Active => Ok(vec![OrgSecretEvent::Deleted {
                    version: secret.version,
                    deleted_by,
                    at,
                }]),
                _ => Err(OrgSecretError::NotFound),
            },
        }
    }
}

#[cfg(test)]
#[path = "org_secret_tests.rs"]
mod tests;
