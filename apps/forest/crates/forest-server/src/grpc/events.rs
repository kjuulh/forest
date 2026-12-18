use forest_grpc_interface::{
    AcknowledgeEventsRequest, AcknowledgeEventsResponse, ListIntegrationEventsRequest,
    ListIntegrationEventsResponse, OrgEvent, SubscribeDurableRequest, SubscribeEventsRequest,
    event_service_server::EventService,
};
use tokio_stream::wrappers::ReceiverStream;
use tonic::{Request, Response, Status};

use crate::state::EventFeatures;

pub struct EventsServer {
    pub features: EventFeatures,
}

#[async_trait::async_trait]
impl EventService for EventsServer {
    type SubscribeStream = ReceiverStream<Result<OrgEvent, Status>>;

    async fn subscribe(
        &self,
        request: Request<SubscribeEventsRequest>,
    ) -> Result<Response<Self::SubscribeStream>, Status> {
        self.features.subscribe.grpc(request).await
    }

    type SubscribeDurableStream = ReceiverStream<Result<OrgEvent, Status>>;

    async fn subscribe_durable(
        &self,
        request: Request<SubscribeDurableRequest>,
    ) -> Result<Response<Self::SubscribeDurableStream>, Status> {
        self.features.subscribe_durable.grpc(request).await
    }

    async fn acknowledge_events(
        &self,
        request: Request<AcknowledgeEventsRequest>,
    ) -> Result<Response<AcknowledgeEventsResponse>, Status> {
        self.features.acknowledge.grpc(request).await
    }

    async fn list_integration_events(
        &self,
        request: Request<ListIntegrationEventsRequest>,
    ) -> Result<Response<ListIntegrationEventsResponse>, Status> {
        self.features.list_integration.grpc(request).await
    }
}
