mod grpc;

use forest_domain::destinations::Destination;
use forest_infrastructure::{
    ports::destinations::DestinationRuntime, runtime::authorize::Authorizer,
};
use forest_persistence::repositories::destinations::Destinations;

#[derive(Clone)]
pub struct GetDestinations {
    auth: Authorizer,
    destinations: Destinations,
    runtime: DestinationRuntime,
}

impl GetDestinations {
    pub fn new(auth: Authorizer, destinations: Destinations, runtime: DestinationRuntime) -> Self {
        Self {
            auth,
            destinations,
            runtime,
        }
    }

    pub async fn handle(&self, organisation: &str) -> anyhow::Result<Vec<Destination>> {
        let mut destinations = self.destinations.list(organisation).await?;
        for destination in &mut destinations {
            let kind = &mut destination.destination_type;
            if let Some(implementation) =
                self.runtime
                    .implementation(&kind.organisation, &kind.name, kind.version)
            {
                kind.fields = implementation.metadata_schema();
            }
        }
        Ok(destinations)
    }
}
