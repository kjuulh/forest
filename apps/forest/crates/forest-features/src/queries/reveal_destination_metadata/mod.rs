mod grpc;

use forest_infrastructure::{
    ports::{destinations::destination_event, org_events::OrgEvents},
    runtime::authorize::Authorizer,
};
use forest_persistence::repositories::destinations::{Destinations, MetadataError};

#[derive(Clone)]
pub struct RevealDestinationMetadata {
    auth: Authorizer,
    destinations: Destinations,
    events: OrgEvents,
}

impl RevealDestinationMetadata {
    pub fn new(auth: Authorizer, destinations: Destinations, events: OrgEvents) -> Self {
        Self {
            auth,
            destinations,
            events,
        }
    }

    pub async fn handle(
        &self,
        organisation: &str,
        name: &str,
        key: &str,
    ) -> Result<String, MetadataError> {
        let value = self
            .destinations
            .metadata_value(organisation, name, key)
            .await?;
        self.events
            .emit(destination_event(
                organisation,
                name,
                "metadata_revealed",
                [("key".into(), key.into())].into(),
            ))
            .await;
        tracing::info!(
            target: "forest_server::grpc::destinations",
            organisation = %organisation,
            destination = %name,
            key = %key,
            "destination metadata revealed"
        );
        Ok(value)
    }
}
