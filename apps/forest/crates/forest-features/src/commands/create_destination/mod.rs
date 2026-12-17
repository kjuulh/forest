mod grpc;

use forest_domain::destinations::{CreateDestinationParams, Destination};
use forest_infrastructure::{
    ports::{
        destinations::{DestinationMetadata, DestinationRuntime, destination_event},
        org_events::OrgEvents,
        secret_refs::DestinationSecrets,
    },
    runtime::authorize::Authorizer,
};
use forest_persistence::repositories::destinations::Destinations;
use forest_pipeline::CommandPipeline;
use uuid::Uuid;

use super::destination_support;

#[derive(Clone)]
pub struct CreateDestination {
    auth: Authorizer,
    pipeline: CommandPipeline,
    destinations: Destinations,
    runtime: DestinationRuntime,
    metadata: DestinationMetadata,
    secrets: DestinationSecrets,
    events: OrgEvents,
}

impl CreateDestination {
    pub fn new(
        auth: Authorizer,
        pipeline: CommandPipeline,
        destinations: Destinations,
        runtime: DestinationRuntime,
        metadata: DestinationMetadata,
        secrets: DestinationSecrets,
        events: OrgEvents,
    ) -> Self {
        Self {
            auth,
            pipeline,
            destinations,
            runtime,
            metadata,
            secrets,
            events,
        }
    }

    pub async fn handle(
        &self,
        destination: Destination,
        owner: Option<Uuid>,
    ) -> anyhow::Result<Vec<String>> {
        let Destination {
            organisation,
            name,
            environment,
            metadata,
            sensitive_keys,
            destination_type,
        } = destination;
        let environment_id = self
            .destinations
            .environment_id(&organisation, &environment)
            .await?;
        destination_support::create(
            &self.pipeline,
            CreateDestinationParams {
                organisation: organisation.clone(),
                name: name.clone(),
                environment: environment.clone(),
                environment_id,
                metadata,
                sensitive_keys,
                type_organisation: destination_type.organisation.clone(),
                type_name: destination_type.name.clone(),
                type_version: destination_type.version as u32,
            },
        )
        .await?;
        self.events
            .emit(destination_event(
                &organisation,
                &name,
                "created",
                [("environment".into(), environment.clone())].into(),
            ))
            .await;
        let widened = match self
            .runtime
            .projects_widened_by(
                &organisation,
                &environment,
                &destination_type.qualified(),
                owner,
            )
            .await
        {
            Ok(projects) => projects,
            Err(e) => {
                tracing::warn!(target: "forest_server::grpc::destinations", "could not work out which projects this destination widens: {e:#}");
                Vec::new()
            }
        };
        Ok(widened)
    }
}
