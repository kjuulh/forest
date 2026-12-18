use std::collections::HashMap;

use forest_domain::destinations::{DestinationType, MetadataFieldSchema};
use forest_features::{
    commands::{
        create_destination::CreateDestination, delete_destination::DeleteDestination,
        move_destination_metadata_to_secret::MoveDestinationMetadataToSecret,
        update_destination::UpdateDestination,
    },
    queries::{
        get_destinations::GetDestinations, list_destination_types::ListDestinationTypes,
        reveal_destination_metadata::RevealDestinationMetadata,
    },
};
use forest_infrastructure::{
    ports::{
        destinations::{
            DestinationImplementation, DestinationMetadata, DestinationMetadataPolicy,
            DestinationRuntime, DestinationRuntimePort,
        },
        org_events::OrgEvents,
        secret_refs::{
            DestinationSecret, DestinationSecretStore, DestinationSecrets, SecretStatus,
        },
    },
    runtime::{authorize::Authorizer, temp_dir::TempDirectories},
};
use forest_persistence::repositories::{
    actor_labels::{ActorLabels, PgActorLabels},
    destinations::{Destinations, PgDestinations},
};
use forest_pipeline::CommandPipeline;
use sqlx::PgPool;
use uuid::Uuid;

use crate::{
    destination_services::{DestinationServices, DestinationServicesState},
    destinations::DestinationService,
    grpc::{authorize::ServerAuthorizer, secrets::to_status},
    secret_refs, secrets,
    services::{destination_selector, event_bus::EventBusState},
};

use super::{EventBusOrgEvents, State, event_sinks::StateSecretRefs};

#[derive(Clone)]
pub(crate) struct DestinationFeatures {
    pub create: CreateDestination,
    pub update: UpdateDestination,
    pub delete: DeleteDestination,
    pub list_types: ListDestinationTypes,
    pub reveal: RevealDestinationMetadata,
    pub move_to_secret: MoveDestinationMetadataToSecret,
    pub get: GetDestinations,
}

pub(crate) trait DestinationsState {
    fn destination_reads(&self) -> Destinations;
    fn destination_features(&self) -> DestinationFeatures;
}

impl DestinationsState for State {
    fn destination_reads(&self) -> Destinations {
        Destinations::new(PgDestinations::new(self.db.clone()))
    }

    fn destination_features(&self) -> DestinationFeatures {
        let reads = self.destination_reads();
        let pipeline = CommandPipeline::new(self.event_store.clone());
        let auth = Authorizer::new(ServerAuthorizer::new(self.db.clone()));
        let runtime = DestinationRuntime::new(ServerDestinationRuntime {
            services: self.destination_services(),
            db: self.db.clone(),
        });
        let metadata = DestinationMetadata::new(ServerMetadataPolicy);
        let secrets = DestinationSecrets::new(StateSecretRefs(self.secret_store.clone()));
        let events = OrgEvents::new(EventBusOrgEvents(self.event_bus()));
        let actors = ActorLabels::new(PgActorLabels::new(self.db.clone()));
        DestinationFeatures {
            create: CreateDestination::new(
                auth.clone(),
                pipeline.clone(),
                reads.clone(),
                runtime.clone(),
                metadata.clone(),
                secrets.clone(),
                events.clone(),
            ),
            update: UpdateDestination::new(
                auth.clone(),
                pipeline.clone(),
                reads.clone(),
                metadata.clone(),
                secrets.clone(),
                events.clone(),
            ),
            delete: DeleteDestination::new(
                auth.clone(),
                pipeline.clone(),
                reads.clone(),
                metadata,
                events.clone(),
            ),
            list_types: ListDestinationTypes::new(runtime.clone()),
            reveal: RevealDestinationMetadata::new(auth.clone(), reads.clone(), events.clone()),
            move_to_secret: MoveDestinationMetadataToSecret::new(
                auth.clone(),
                pipeline,
                reads.clone(),
                secrets,
                actors,
                events,
            ),
            get: GetDestinations::new(auth, reads, runtime),
        }
    }
}

pub(crate) trait TempDirectoriesState {
    fn temp_directories(&self) -> TempDirectories;
}

impl TempDirectoriesState for State {
    fn temp_directories(&self) -> TempDirectories {
        TempDirectories::new(self.temp_cleanup.clone())
    }
}

struct ServerDestinationRuntime {
    services: DestinationServices,
    db: PgPool,
}

#[async_trait::async_trait]
impl DestinationRuntimePort for ServerDestinationRuntime {
    fn list_types(&self) -> Vec<DestinationType> {
        self.services.list_types()
    }

    fn implementation(
        &self,
        organisation: &str,
        name: &str,
        version: usize,
    ) -> Option<&dyn DestinationImplementation> {
        self.services
            .get_destination(organisation, name, version)
            .map(|service| service as &dyn DestinationImplementation)
    }

    async fn projects_widened_by(
        &self,
        organisation: &str,
        environment: &str,
        destination_type: &str,
        owner: Option<Uuid>,
    ) -> anyhow::Result<Vec<String>> {
        destination_selector::projects_widened_by(
            &self.db,
            organisation,
            environment,
            destination_type,
            owner,
        )
        .await
    }
}

#[async_trait::async_trait]
impl DestinationImplementation for DestinationService {
    fn metadata_schema(&self) -> Vec<MetadataFieldSchema> {
        self.metadata_schema()
    }

    async fn validate_metadata(&self, metadata: &HashMap<String, String>) -> anyhow::Result<()> {
        self.validate_metadata(metadata).await
    }
}

struct ServerMetadataPolicy;

impl DestinationMetadataPolicy for ServerMetadataPolicy {
    fn validate_references(
        &self,
        organisation: &str,
        metadata: &HashMap<String, String>,
    ) -> Result<(), String> {
        secret_refs::validate_metadata(organisation, metadata)
    }

    fn raw_credential_warnings(
        &self,
        organisation: &str,
        name: &str,
        metadata: &HashMap<String, String>,
    ) -> Vec<String> {
        secret_refs::raw_credential_warnings(organisation, name, metadata)
    }

    fn has_phase_credentials(&self, metadata: &HashMap<String, String>) -> bool {
        secret_refs::has_phase_credentials(metadata)
    }

    fn has_github_modules(&self, metadata: &HashMap<String, String>) -> bool {
        metadata.contains_key(secret_refs::GITHUB_MODULES)
    }

    fn validate_phase_metadata(
        &self,
        organisation: &str,
        destination_type: (&str, &str, usize),
        metadata: &HashMap<String, String>,
        sensitive_keys: &[String],
    ) -> Result<(), String> {
        secret_refs::validate_phase_metadata(
            organisation,
            destination_type,
            metadata,
            sensitive_keys,
        )
    }
}

#[async_trait::async_trait]
impl DestinationSecretStore for StateSecretRefs {
    fn validate_name(&self, name: &str) -> Result<(), SecretStatus> {
        secrets::validate_name(name).map_err(to_status)
    }

    async fn get(
        &self,
        organisation: &str,
        name: &str,
    ) -> Result<Option<DestinationSecret>, SecretStatus> {
        self.0
            .get(organisation, name)
            .await
            .map_err(to_status)
            .map(|metadata| {
                metadata.map(|secret| DestinationSecret {
                    version: secret.version,
                    restricted: !secret.policy.is_empty(),
                })
            })
    }

    async fn set(
        &self,
        organisation: &str,
        name: &str,
        value: &str,
        by: &str,
    ) -> Result<i64, SecretStatus> {
        self.0
            .set(organisation, name, value, by)
            .await
            .map_err(to_status)
            .map(|secret| secret.version)
    }
}
