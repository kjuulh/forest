use std::{collections::HashMap, fmt::Display, sync::Arc};

use forest_models::Destination;

use crate::{
    State,
    destinations::{
        fluxv1::FluxV1Destination,
        foragev1::ForageV1Destination,
        genericv1::GenericV1Destination,
        kubernetesv1::KubernetesV1Destination,
        logger::DestinationLogger,
        noopv1::NoopV1Destination,
        terraformv1::{TerraformStateStoreState, TerraformV1Destination},
    },
    services::{
        artifact_staging_registry::ArtifactStagingRegistryState, event_bus::EventBusState,
        release_logs_registry::ReleaseLogsRegistry, release_registry::ReleaseItem,
        release_token_registry::ReleaseTokenRegistryState,
    },
    temp_dir::TempDirectoriesState,
};

pub mod fluxv1;
pub mod foragev1;
pub mod genericv1;
pub mod in_process_backend;
pub mod kubernetesv1;
pub mod noopv1;
pub mod terraform_credentials;
pub mod terraform_locks;
pub mod terraform_plans;
pub mod terraformv1;

pub mod logger;

#[derive(Clone)]
pub struct DestinationService {
    inner: Arc<dyn DestinationEdge + Send + Sync + 'static>,
    release_logs_registry: ReleaseLogsRegistry,
}

impl DestinationService {
    pub fn new<T: DestinationEdge + Send + Sync + 'static>(
        t: T,
        release_logs_registry: ReleaseLogsRegistry,
    ) -> Self {
        Self {
            inner: Arc::new(t),
            release_logs_registry,
        }
    }

    pub fn new_flux_v1(state: &State, release_logs_registry: ReleaseLogsRegistry) -> Self {
        Self::new(
            FluxV1Destination {
                temp: state.temp_directories(),
                artifact_files: state.artifact_staging_registry(),
                db: state.db.clone(),
                nats: state.nats.clone(),
            },
            release_logs_registry,
        )
    }

    pub fn new_kubernetes_v1(release_logs_registry: ReleaseLogsRegistry) -> Self {
        Self::new(KubernetesV1Destination {}, release_logs_registry)
    }

    pub fn new_forage_v1(release_logs_registry: ReleaseLogsRegistry) -> Self {
        Self::new(ForageV1Destination {}, release_logs_registry)
    }

    pub fn new_generic_v1(state: &State, release_logs_registry: ReleaseLogsRegistry) -> Self {
        Self::new(
            GenericV1Destination {
                artifact_files: state.artifact_staging_registry(),
                db: state.db.clone(),
                nats: state.nats.clone(),
                release_tokens: state.release_token_registry(),
                external_host: state.config.external_host.clone(),
            },
            release_logs_registry,
        )
    }

    pub fn new_noop_v1(release_logs_registry: ReleaseLogsRegistry) -> Self {
        Self::new(NoopV1Destination {}, release_logs_registry)
    }

    pub fn new_terraform_v1(state: &State, release_logs_registry: ReleaseLogsRegistry) -> Self {
        Self::new(
            TerraformV1Destination {
                secrets: state.secret_store.clone(),
                temp: state.temp_directories(),
                artifact_files: state.artifact_staging_registry(),
                tf_state: state.terraform_state_store(),
                plans: terraform_plans::TerraformPlanStore::new(state.db.clone()),
                integration_events: crate::services::integration_events::IntegrationEvents::new(
                    state.db.clone(),
                    state.event_store.clone(),
                ),
                release_policies: crate::services::release_policy::ReleasePolicies::new(
                    state.event_store.clone(),
                ),
                events: state.event_bus(),
                preview_address_seed: state.config.access_token_secret_key.clone(),
            },
            release_logs_registry,
        )
    }

    #[inline(always)]
    pub fn name(&self) -> DestinationIndex {
        self.inner.name()
    }

    pub fn description(&self) -> &str {
        self.inner.description()
    }

    pub fn metadata_schema(&self) -> Vec<forest_models::MetadataFieldSchema> {
        self.inner.metadata_schema()
    }

    pub async fn validate_metadata(
        &self,
        metadata: &HashMap<String, String>,
    ) -> anyhow::Result<()> {
        self.inner.validate_metadata(metadata).await
    }

    pub(crate) async fn prepare(
        &self,
        logger: &DestinationLogger,
        staged_release: &ReleaseItem,
        destination: &Destination,
    ) -> anyhow::Result<()> {
        tracing::debug!(id =% staged_release.id, destination =% self.name(), "preparing release");

        self.inner
            .prepare(logger, staged_release, destination)
            .await
    }

    pub(crate) async fn release(
        &self,
        logger: &DestinationLogger,
        staged_release: &ReleaseItem,
        destination: &Destination,
    ) -> anyhow::Result<()> {
        tracing::debug!(id =% staged_release.id, destination =% self.name(), "running release");

        self.inner
            .release(logger, staged_release, destination)
            .await
    }

    pub(crate) async fn plan(
        &self,
        logger: &DestinationLogger,
        staged_release: &ReleaseItem,
        destination: &Destination,
    ) -> anyhow::Result<Option<String>> {
        tracing::debug!(id =% staged_release.id, destination =% self.name(), "running plan");

        self.inner.plan(logger, staged_release, destination).await
    }

    pub(crate) async fn intake(
        &self,
        release: &ReleaseItem,
        destination: &Destination,
    ) -> anyhow::Result<terraformv1::Intake> {
        self.inner.intake(release, destination).await
    }

    pub(crate) async fn validate(
        &self,
        logger: &DestinationLogger,
        release: &ReleaseItem,
        destination: &Destination,
    ) -> anyhow::Result<ValidationReport> {
        tracing::debug!(id =% release.id, destination =% self.name(), "validating release");

        self.inner.validate(logger, release, destination).await
    }

    pub fn supports_plan(&self) -> bool {
        self.inner.supports_plan()
    }

    pub(crate) async fn drift(
        &self,
        logger: &DestinationLogger,
        deployed: &ReleaseItem,
        destination: &Destination,
    ) -> anyhow::Result<Option<Vec<DriftReport>>> {
        tracing::debug!(id =% deployed.id, destination =% self.name(), "checking drift");

        self.inner.drift(logger, deployed, destination).await
    }

    pub(crate) async fn remaining_changes(
        &self,
        logger: &DestinationLogger,
        release: &ReleaseItem,
        destination: &Destination,
    ) -> anyhow::Result<Option<usize>> {
        tracing::debug!(id =% release.id, destination =% self.name(), "re-planning after an interrupted apply");

        self.inner
            .remaining_changes(logger, release, destination)
            .await
    }

    fn create_logger(&self, staged_release: &ReleaseItem) -> DestinationLogger {
        DestinationLogger::new(staged_release.clone(), self.release_logs_registry.clone())
    }
}

#[async_trait::async_trait]
pub trait DestinationEdge {
    fn name(&self) -> DestinationIndex;

    fn description(&self) -> &str {
        ""
    }

    fn metadata_schema(&self) -> Vec<forest_models::MetadataFieldSchema> {
        vec![]
    }

    #[allow(unused_variables)]
    async fn validate_metadata(&self, metadata: &HashMap<String, String>) -> anyhow::Result<()> {
        Ok(())
    }

    #[allow(unused_variables)]
    async fn prepare(
        &self,
        logger: &DestinationLogger,
        release: &ReleaseItem,
        destination: &Destination,
    ) -> anyhow::Result<()> {
        Ok(())
    }
    async fn release(
        &self,
        logger: &DestinationLogger,
        release: &ReleaseItem,
        destination: &Destination,
    ) -> anyhow::Result<()>;

    #[allow(unused_variables)]
    async fn plan(
        &self,
        logger: &DestinationLogger,
        release: &ReleaseItem,
        destination: &Destination,
    ) -> anyhow::Result<Option<String>> {
        Ok(None)
    }

    #[allow(unused_variables)]
    async fn validate(
        &self,
        logger: &DestinationLogger,
        release: &ReleaseItem,
        destination: &Destination,
    ) -> anyhow::Result<ValidationReport> {
        anyhow::bail!("this destination cannot run validation")
    }

    async fn intake(
        &self,
        _release: &ReleaseItem,
        _destination: &Destination,
    ) -> anyhow::Result<terraformv1::Intake> {
        anyhow::bail!("this destination cannot run native intake")
    }

    fn supports_plan(&self) -> bool {
        false
    }

    #[allow(unused_variables)]
    async fn drift(
        &self,
        logger: &DestinationLogger,
        deployed: &ReleaseItem,
        destination: &Destination,
    ) -> anyhow::Result<Option<Vec<DriftReport>>> {
        Ok(None)
    }

    /// Plans the release again after an apply that was interrupted once it
    /// had started, and counts the changes still to make, without applying
    /// anything. `None` when this destination cannot plan. Only a destination
    /// that records `ApplyStarted` is asked.
    #[allow(unused_variables)]
    async fn remaining_changes(
        &self,
        logger: &DestinationLogger,
        release: &ReleaseItem,
        destination: &Destination,
    ) -> anyhow::Result<Option<usize>> {
        Ok(None)
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ValidationReport {
    pub valid: bool,
    pub error_count: u32,
    pub warning_count: u32,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DriftReport {
    pub work_dir: String,
    pub drifted: bool,
    pub output: String,
}

#[derive(Debug, Clone, PartialEq)]
pub struct DestinationIndex {
    pub organisation: String,
    pub name: String,
    pub version: usize,
}

impl Display for DestinationIndex {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_fmt(format_args!(
            "{}/{}@{}",
            self.organisation, self.name, self.version
        ))
    }
}
