use std::{
    collections::{BTreeMap, HashMap},
    sync::Arc,
};

use async_trait::async_trait;
use forest_domain::destinations::{DestinationType, MetadataFieldSchema};
use uuid::Uuid;

use super::org_events::OrgEvent;

pub fn destination_event(
    organisation: &str,
    name: &str,
    action: &'static str,
    metadata: BTreeMap<String, String>,
) -> OrgEvent {
    OrgEvent {
        organisation: organisation.into(),
        project: String::new(),
        resource_type: "destination",
        action,
        resource_id: name.into(),
        metadata,
    }
}

#[async_trait]
pub trait DestinationImplementation: Send + Sync {
    fn metadata_schema(&self) -> Vec<MetadataFieldSchema>;
    async fn validate_metadata(&self, metadata: &HashMap<String, String>) -> anyhow::Result<()>;
}

#[async_trait]
pub trait DestinationRuntimePort: Send + Sync {
    fn list_types(&self) -> Vec<DestinationType>;
    fn implementation(
        &self,
        organisation: &str,
        name: &str,
        version: usize,
    ) -> Option<&dyn DestinationImplementation>;
    async fn projects_widened_by(
        &self,
        organisation: &str,
        environment: &str,
        destination_type: &str,
        owner: Option<Uuid>,
    ) -> anyhow::Result<Vec<String>>;
}

#[derive(Clone)]
pub struct DestinationRuntime(Arc<dyn DestinationRuntimePort>);

impl DestinationRuntime {
    pub fn new(port: impl DestinationRuntimePort + 'static) -> Self {
        Self(Arc::new(port))
    }

    pub fn list_types(&self) -> Vec<DestinationType> {
        self.0.list_types()
    }

    pub fn implementation(
        &self,
        organisation: &str,
        name: &str,
        version: usize,
    ) -> Option<&dyn DestinationImplementation> {
        self.0.implementation(organisation, name, version)
    }

    pub async fn projects_widened_by(
        &self,
        organisation: &str,
        environment: &str,
        destination_type: &str,
        owner: Option<Uuid>,
    ) -> anyhow::Result<Vec<String>> {
        self.0
            .projects_widened_by(organisation, environment, destination_type, owner)
            .await
    }
}

pub trait DestinationMetadataPolicy: Send + Sync {
    fn validate_references(
        &self,
        organisation: &str,
        metadata: &HashMap<String, String>,
    ) -> Result<(), String>;
    fn raw_credential_warnings(
        &self,
        organisation: &str,
        name: &str,
        metadata: &HashMap<String, String>,
    ) -> Vec<String>;
    fn has_phase_credentials(&self, metadata: &HashMap<String, String>) -> bool;
    fn has_github_modules(&self, metadata: &HashMap<String, String>) -> bool;
    fn validate_phase_metadata(
        &self,
        organisation: &str,
        destination_type: (&str, &str, usize),
        metadata: &HashMap<String, String>,
        sensitive_keys: &[String],
    ) -> Result<(), String>;
}

#[derive(Clone)]
pub struct DestinationMetadata(Arc<dyn DestinationMetadataPolicy>);

impl DestinationMetadata {
    pub fn new(policy: impl DestinationMetadataPolicy + 'static) -> Self {
        Self(Arc::new(policy))
    }

    pub fn policy(&self) -> &dyn DestinationMetadataPolicy {
        &*self.0
    }
}
