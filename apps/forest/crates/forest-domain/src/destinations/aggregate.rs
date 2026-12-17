use std::collections::HashMap;

use mire::Aggregate;
use uuid::Uuid;

use super::DestinationEvent;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DestinationStatus {
    NonExistent,
    Active,
    Deleted,
}

#[derive(Debug)]
pub struct DestinationAggregate {
    pub status: DestinationStatus,
    pub destination_id: Option<Uuid>,
    pub organisation: String,
    pub name: String,
    pub environment: String,
    pub environment_id: Option<Uuid>,
    pub metadata: HashMap<String, String>,
    pub sensitive_keys: Vec<String>,
    pub type_organisation: String,
    pub type_name: String,
    pub type_version: u32,
}

impl Default for DestinationAggregate {
    fn default() -> Self {
        Self {
            status: DestinationStatus::NonExistent,
            destination_id: None,
            organisation: String::new(),
            name: String::new(),
            environment: String::new(),
            environment_id: None,
            metadata: HashMap::new(),
            sensitive_keys: Vec::new(),
            type_organisation: String::new(),
            type_name: String::new(),
            type_version: 0,
        }
    }
}

impl Aggregate for DestinationAggregate {
    type Event = DestinationEvent;

    fn stream_category() -> &'static str {
        "destination"
    }

    fn apply(&mut self, event: &DestinationEvent) {
        match event {
            DestinationEvent::Created {
                destination_id,
                organisation,
                name,
                environment,
                environment_id,
                metadata,
                type_organisation,
                type_name,
                type_version,
                sensitive_keys,
            } => {
                self.status = DestinationStatus::Active;
                self.destination_id = Some(*destination_id);
                self.organisation.clone_from(organisation);
                self.name.clone_from(name);
                self.environment.clone_from(environment);
                self.environment_id = Some(*environment_id);
                self.metadata.clone_from(metadata);
                self.sensitive_keys.clone_from(sensitive_keys);
                self.type_organisation.clone_from(type_organisation);
                self.type_name.clone_from(type_name);
                self.type_version = *type_version;
            }
            DestinationEvent::MetadataUpdated { metadata } => {
                self.metadata.clone_from(metadata);
            }
            DestinationEvent::SensitiveKeysUpdated { sensitive_keys } => {
                self.sensitive_keys.clone_from(sensitive_keys);
            }
            DestinationEvent::Deleted => {
                self.status = DestinationStatus::Deleted;
            }
        }
    }
}

pub fn stream_key(organisation: &str, name: &str) -> String {
    format!("{organisation}/{name}")
}
