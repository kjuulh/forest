use std::collections::HashMap;

use anyhow::bail;
use mire::Command;
use uuid::Uuid;

use super::{DestinationAggregate, DestinationEvent, DestinationStatus};

pub struct CreateDestinationParams {
    pub organisation: String,
    pub name: String,
    pub environment: String,
    pub environment_id: Uuid,
    pub metadata: HashMap<String, String>,
    pub sensitive_keys: Vec<String>,
    pub type_organisation: String,
    pub type_name: String,
    pub type_version: u32,
}

impl CreateDestinationParams {
    fn created(self, destination_id: Uuid) -> DestinationEvent {
        DestinationEvent::Created {
            destination_id,
            organisation: self.organisation,
            name: self.name,
            environment: self.environment,
            environment_id: self.environment_id,
            metadata: self.metadata,
            type_organisation: self.type_organisation,
            type_name: self.type_name,
            type_version: self.type_version,
            sensitive_keys: normalise_keys(self.sensitive_keys),
        }
    }
}

pub enum DestinationCommand {
    Create {
        params: CreateDestinationParams,
        new_id: fn() -> Uuid,
    },
    Restore {
        params: CreateDestinationParams,
        destination_id: Uuid,
    },
    UpdateMetadata {
        metadata: HashMap<String, String>,
        merge: bool,
    },
    UpdateSensitiveKeys(Vec<String>),
    Delete,
}

impl Command for DestinationCommand {
    type Aggregate = DestinationAggregate;
    type Error = anyhow::Error;
    type Events = [DestinationEvent; 1];

    fn handle(self, state: &DestinationAggregate) -> anyhow::Result<Self::Events> {
        let event = match self {
            Self::Create { params, new_id } => state.create(params, new_id)?,
            Self::Restore {
                params,
                destination_id,
            } => {
                if state.status != DestinationStatus::NonExistent {
                    bail!(
                        "destination {}/{} already has a stream",
                        params.organisation,
                        params.name
                    );
                }
                params.created(destination_id)
            }
            Self::UpdateMetadata {
                mut metadata,
                merge,
            } => {
                if merge {
                    let mut merged = state.metadata.clone();
                    merged.extend(metadata);
                    metadata = merged;
                }
                require_active(state, "destination has been deleted")?;
                DestinationEvent::MetadataUpdated { metadata }
            }
            Self::UpdateSensitiveKeys(sensitive_keys) => {
                require_active(state, "destination has been deleted")?;
                DestinationEvent::SensitiveKeysUpdated {
                    sensitive_keys: normalise_keys(sensitive_keys),
                }
            }
            Self::Delete => {
                require_active(state, "destination is already deleted")?;
                DestinationEvent::Deleted
            }
        };
        Ok([event])
    }
}

impl DestinationAggregate {
    fn create(
        &self,
        params: CreateDestinationParams,
        new_id: fn() -> Uuid,
    ) -> anyhow::Result<DestinationEvent> {
        match self.status {
            DestinationStatus::Active => {
                bail!(
                    "destination {}/{} already exists",
                    params.organisation,
                    params.name
                );
            }
            DestinationStatus::Deleted => {
                bail!(
                    "destination {}/{} has been deleted",
                    params.organisation,
                    params.name
                );
            }
            DestinationStatus::NonExistent => {}
        }
        Ok(params.created(new_id()))
    }
}

fn require_active(state: &DestinationAggregate, deleted: &'static str) -> anyhow::Result<()> {
    match state.status {
        DestinationStatus::NonExistent => bail!("destination does not exist"),
        DestinationStatus::Deleted => bail!(deleted),
        DestinationStatus::Active => Ok(()),
    }
}

fn normalise_keys(mut keys: Vec<String>) -> Vec<String> {
    keys.retain(|k| !k.trim().is_empty());
    keys.sort();
    keys.dedup();
    keys
}
