mod grpc;

use bytes::Bytes;
use forest_infrastructure::{
    ports::release_health_events::ReleaseHealthEvents, runtime::authorize::Authorizer,
};
use futures::Stream;
use uuid::Uuid;

#[derive(Clone)]
pub struct WatchReleaseHealth {
    events: ReleaseHealthEvents,
    auth: Authorizer,
}

impl WatchReleaseHealth {
    pub fn new(events: ReleaseHealthEvents, auth: Authorizer) -> Self {
        Self { events, auth }
    }

    pub async fn handle(
        self,
        release_intent_id: Uuid,
    ) -> Result<impl Stream<Item = Bytes>, impl std::error::Error> {
        self.events.subscribe(release_intent_id).await
    }
}
