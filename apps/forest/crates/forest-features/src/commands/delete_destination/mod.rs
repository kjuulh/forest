mod grpc;

use forest_domain::destinations::DestinationCommand;
use forest_infrastructure::{
    ports::{
        destinations::{DestinationMetadata, destination_event},
        org_events::OrgEvents,
    },
    runtime::authorize::Authorizer,
};
use forest_persistence::repositories::destinations::Destinations;
use forest_pipeline::CommandPipeline;

use super::destination_support;

#[derive(Clone)]
pub struct DeleteDestination {
    auth: Authorizer,
    pipeline: CommandPipeline,
    destinations: Destinations,
    metadata: DestinationMetadata,
    events: OrgEvents,
}

impl DeleteDestination {
    pub fn new(
        auth: Authorizer,
        pipeline: CommandPipeline,
        destinations: Destinations,
        metadata: DestinationMetadata,
        events: OrgEvents,
    ) -> Self {
        Self {
            auth,
            pipeline,
            destinations,
            metadata,
            events,
        }
    }

    pub async fn handle(&self, organisation: &str, name: &str) -> anyhow::Result<()> {
        destination_support::mutate(
            &self.pipeline,
            &self.destinations,
            "delete_destination",
            organisation,
            name,
            DestinationCommand::Delete,
        )
        .await?;
        self.events
            .emit(destination_event(
                organisation,
                name,
                "deleted",
                Default::default(),
            ))
            .await;
        Ok(())
    }
}
