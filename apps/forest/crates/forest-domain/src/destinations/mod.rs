mod aggregate;
mod commands;
mod events;
mod metadata;

#[cfg(test)]
mod tests;

pub use aggregate::{DestinationAggregate, DestinationStatus, stream_key};
pub use commands::{CreateDestinationParams, DestinationCommand};
pub use events::DestinationEvent;
pub use metadata::{RELEASE_PROJECT, reject_native_private_inputs, release_project};

use std::{
    collections::{BTreeSet, HashMap},
    fmt::Display,
};

use crate::secret_reference::SecretReference;

pub struct Destination {
    pub organisation: String,
    pub name: String,
    pub environment: String,
    pub metadata: HashMap<String, String>,

    pub sensitive_keys: Vec<String>,

    pub destination_type: DestinationType,
}

impl Destination {
    pub fn new(
        organisation: &str,
        name: &str,
        environment: &str,
        metadata: HashMap<String, String>,
        destination_type: DestinationType,
    ) -> Self {
        Self {
            organisation: organisation.into(),
            name: name.into(),
            environment: environment.into(),
            metadata,
            sensitive_keys: Vec::new(),
            destination_type,
        }
    }

    pub fn with_sensitive_keys(mut self, sensitive_keys: Vec<String>) -> Self {
        self.sensitive_keys = sensitive_keys;
        self
    }

    /// Includes declared keys absent from `metadata`, so an unset credential still reads protected.
    pub fn sensitive_metadata_keys(&self) -> BTreeSet<&str> {
        self.destination_type
            .sensitive_field_names()
            .chain(self.sensitive_keys.iter().map(String::as_str))
            .collect()
    }

    pub fn is_sensitive_key(&self, key: &str) -> bool {
        self.destination_type
            .sensitive_field_names()
            .any(|f| f == key)
            || self.sensitive_keys.iter().any(|k| k == key)
    }

    /// Sensitivity is declared, never inferred from the key's name. A
    /// `secret://` reference is only a name, so it is never withheld.
    pub fn partition_metadata(&self) -> (HashMap<String, String>, Vec<String>) {
        let mut visible = HashMap::with_capacity(self.metadata.len());
        let mut withheld = Vec::new();

        for (key, value) in &self.metadata {
            if self.is_sensitive_key(key) && !SecretReference::is_reference(value) {
                withheld.push(key.clone());
            } else {
                visible.insert(key.clone(), value.clone());
            }
        }

        withheld.sort();
        (visible, withheld)
    }
}

impl Display for Destination {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.name)
    }
}

pub struct MetadataFieldSchema {
    pub name: String,
    pub label: String,
    pub description: String,
    pub required: bool,
    pub field_type: String,
    pub default_value: String,
    pub sensitive: bool,
}

pub struct DestinationType {
    pub organisation: String,
    pub name: String,
    pub version: usize,
    pub description: String,
    pub fields: Vec<MetadataFieldSchema>,
}

impl DestinationType {
    /// The one spelling of a destination type; CLI, server and `forest.cue` must all agree on it.
    pub fn qualified(&self) -> String {
        format!("{}/{}@{}", self.organisation, self.name, self.version)
    }

    pub fn sensitive_field_names(&self) -> impl Iterator<Item = &str> {
        self.fields
            .iter()
            .filter(|f| f.sensitive)
            .map(|f| f.name.as_str())
    }
}

impl Display for DestinationType {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}/{}@{}", self.organisation, self.name, self.version)
    }
}
