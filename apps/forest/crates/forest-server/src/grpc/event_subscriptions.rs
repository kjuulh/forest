use forest_grpc_interface::{event_subscription_service_server::EventSubscriptionService, *};
use tonic::{Request, Response, Status};

use crate::state::EventSubscriptionFeatures;

pub struct EventSubscriptionsServer {
    pub features: EventSubscriptionFeatures,
}

#[async_trait::async_trait]
impl EventSubscriptionService for EventSubscriptionsServer {
    async fn create_event_subscription(
        &self,
        request: Request<CreateEventSubscriptionRequest>,
    ) -> Result<Response<CreateEventSubscriptionResponse>, Status> {
        self.features.create.grpc(request).await
    }

    async fn update_event_subscription(
        &self,
        request: Request<UpdateEventSubscriptionRequest>,
    ) -> Result<Response<UpdateEventSubscriptionResponse>, Status> {
        self.features.update.grpc(request).await
    }

    async fn delete_event_subscription(
        &self,
        request: Request<DeleteEventSubscriptionRequest>,
    ) -> Result<Response<DeleteEventSubscriptionResponse>, Status> {
        self.features.delete.grpc(request).await
    }

    async fn list_event_subscriptions(
        &self,
        request: Request<ListEventSubscriptionsRequest>,
    ) -> Result<Response<ListEventSubscriptionsResponse>, Status> {
        self.features.list.grpc(request).await
    }
}
