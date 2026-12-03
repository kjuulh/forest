use std::collections::BTreeSet;

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

/// One organisation secret's lifecycle. Events never carry the value or any
/// key material: the sealed value lives in `org_secret_values`, which a delete
/// or re-seal overwrites. The stream stays short (a few sets, settings changes
/// and a re-seal a quarter), so it has no snapshot.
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
    MetadataUpdated {
        description: String,
        #[serde(default)]
        rotate_after_days: Option<u32>,
        updated_by: String,
        at: DateTime<Utc>,
    },
    PolicySet {
        selectors: Vec<String>,
        set_by: String,
        at: DateTime<Utc>,
    },
    VersionDisabled {
        version: i64,
        disabled_by: String,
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

#[derive(Debug, Default, Clone)]
pub struct OrgSecret {
    pub status: OrgSecretStatus,
    pub version: i64,
    /// The first version set since the secret was (re)created; older versions
    /// belong to a deleted incarnation.
    pub first_version: i64,
    pub description: String,
    pub rotate_after_days: Option<u32>,
    pub policy: Vec<String>,
    pub disabled: BTreeSet<i64>,
}

impl mire::Aggregate for OrgSecret {
    type Event = OrgSecretEvent;

    fn stream_category() -> &'static str {
        "forest-org-secret"
    }

    fn apply(&mut self, event: &OrgSecretEvent) {
        match event {
            OrgSecretEvent::Set { version, .. } => {
                if self.status != OrgSecretStatus::Active {
                    self.first_version = *version;
                }
                self.status = OrgSecretStatus::Active;
                self.version = *version;
            }
            OrgSecretEvent::Resealed { .. } => {}
            OrgSecretEvent::Deleted { .. } => {
                *self = OrgSecret {
                    status: OrgSecretStatus::Deleted,
                    version: self.version,
                    ..OrgSecret::default()
                };
            }
            OrgSecretEvent::MetadataUpdated {
                description,
                rotate_after_days,
                ..
            } => {
                self.description = description.clone();
                self.rotate_after_days = *rotate_after_days;
            }
            OrgSecretEvent::PolicySet { selectors, .. } => self.policy = selectors.clone(),
            OrgSecretEvent::VersionDisabled { version, .. } => {
                self.disabled.insert(*version);
            }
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
    #[error("the secret has no version {0}")]
    NoSuchVersion(i64),
    #[error("{0}")]
    Invalid(String),
    #[error("the use policy changed since it was read")]
    PolicyChanged,
}

pub const MAX_DESCRIPTION_CHARS: usize = 1024;
pub const MAX_ROTATE_AFTER_DAYS: u32 = 3650;

/// Settings to change; `None` leaves one as it is.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SecretSettings {
    pub description: Option<String>,
    /// `Some(None)` clears the rotation interval.
    pub rotate_after_days: Option<Option<u32>>,
    /// `Some(vec![])` allows any use within the organisation.
    pub policy: Option<Vec<String>>,
    /// The policy the caller last saw. When set, a policy change is refused
    /// unless the current policy still equals it, so a stale form cannot
    /// widen a policy someone narrowed meanwhile.
    pub expected_policy: Option<Vec<String>>,
}

impl SecretSettings {
    pub fn is_empty(&self) -> bool {
        self.description.is_none() && self.rotate_after_days.is_none() && self.policy.is_none()
    }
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
    Configure {
        settings: SecretSettings,
        by: String,
        at: DateTime<Utc>,
    },
    DisableVersion {
        version: i64,
        by: String,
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
            OrgSecretCommand::Configure { settings, by, at } => {
                if secret.status != OrgSecretStatus::Active {
                    return Err(OrgSecretError::NotFound);
                }
                configure(secret, settings, by, at)
            }
            OrgSecretCommand::DisableVersion { version, by, at } => {
                if secret.status != OrgSecretStatus::Active {
                    return Err(OrgSecretError::NotFound);
                }
                if version < secret.first_version || version > secret.version {
                    return Err(OrgSecretError::NoSuchVersion(version));
                }
                if secret.disabled.contains(&version) {
                    return Ok(vec![]);
                }
                Ok(vec![OrgSecretEvent::VersionDisabled {
                    version,
                    disabled_by: by,
                    at,
                }])
            }
        }
    }
}

fn configure(
    secret: &OrgSecret,
    settings: SecretSettings,
    by: String,
    at: DateTime<Utc>,
) -> Result<Vec<OrgSecretEvent>, OrgSecretError> {
    let description = match settings.description {
        Some(d) => {
            let d = d.trim().to_string();
            if d.chars().count() > MAX_DESCRIPTION_CHARS || d.chars().any(char::is_control) {
                return Err(OrgSecretError::Invalid(format!(
                    "a description is at most {MAX_DESCRIPTION_CHARS} characters on one line"
                )));
            }
            d
        }
        None => secret.description.clone(),
    };
    let rotate_after_days = match settings.rotate_after_days {
        Some(Some(days)) if days == 0 || days > MAX_ROTATE_AFTER_DAYS => {
            return Err(OrgSecretError::Invalid(format!(
                "a rotation interval is 1 to {MAX_ROTATE_AFTER_DAYS} days"
            )));
        }
        Some(days) => days,
        None => secret.rotate_after_days,
    };
    if settings.policy.is_some()
        && let Some(expected) = &settings.expected_policy
    {
        let expected: Vec<String> = forest_models::secret_policy::normalise(expected)
            .map_err(OrgSecretError::Invalid)?
            .iter()
            .map(ToString::to_string)
            .collect();
        if expected != secret.policy {
            return Err(OrgSecretError::PolicyChanged);
        }
    }
    let policy = match settings.policy {
        Some(selectors) => forest_models::secret_policy::normalise(&selectors)
            .map_err(OrgSecretError::Invalid)?
            .iter()
            .map(ToString::to_string)
            .collect(),
        None => secret.policy.clone(),
    };

    let mut events = Vec::new();
    if description != secret.description || rotate_after_days != secret.rotate_after_days {
        events.push(OrgSecretEvent::MetadataUpdated {
            description,
            rotate_after_days,
            updated_by: by.clone(),
            at,
        });
    }
    if policy != secret.policy {
        events.push(OrgSecretEvent::PolicySet {
            selectors: policy,
            set_by: by,
            at,
        });
    }
    Ok(events)
}

#[cfg(test)]
#[path = "org_secret_tests.rs"]
mod tests;
