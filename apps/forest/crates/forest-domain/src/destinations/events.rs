use std::collections::HashMap;

use mire::EventData;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type")]
pub enum DestinationEvent {
    Created {
        destination_id: Uuid,
        organisation: String,
        name: String,
        environment: String,
        environment_id: Uuid,
        metadata: HashMap<String, String>,
        type_organisation: String,
        type_name: String,
        type_version: u32,
        #[serde(default)]
        sensitive_keys: Vec<String>,
    },
    MetadataUpdated {
        metadata: HashMap<String, String>,
    },
    SensitiveKeysUpdated {
        sensitive_keys: Vec<String>,
    },
    Deleted,
}

impl EventData for DestinationEvent {
    fn event_type(&self) -> &'static str {
        match self {
            DestinationEvent::Created { .. } => "destination.created",
            DestinationEvent::MetadataUpdated { .. } => "destination.metadata_updated",
            DestinationEvent::SensitiveKeysUpdated { .. } => "destination.sensitive_keys_updated",
            DestinationEvent::Deleted => "destination.deleted",
        }
    }
}
