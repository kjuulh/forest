//! The tonic service: one delegating line per RPC. The work lives in `forest-features`, and the
//! feature group is built once, where the service is mounted.

use forest_grpc_interface::{
    CreateEventSinkRequest, CreateEventSinkResponse, DeleteEventSinkRequest,
    DeleteEventSinkResponse, GetEventSinkRequest, GetEventSinkResponse, ImportEventSinkRequest,
    ImportEventSinkResponse, ListEventSinksRequest, ListEventSinksResponse, UpdateEventSinkRequest,
    UpdateEventSinkResponse, event_sink_service_server::EventSinkService,
};
use tonic::{Request, Response, Status};

use crate::state::EventSinkFeatures;

pub struct EventSinksServer {
    pub features: EventSinkFeatures,
}

#[async_trait::async_trait]
impl EventSinkService for EventSinksServer {
    async fn create_event_sink(
        &self,
        request: Request<CreateEventSinkRequest>,
    ) -> Result<Response<CreateEventSinkResponse>, Status> {
        self.features.create.grpc(request).await
    }

    async fn update_event_sink(
        &self,
        request: Request<UpdateEventSinkRequest>,
    ) -> Result<Response<UpdateEventSinkResponse>, Status> {
        self.features.update.grpc(request).await
    }

    async fn delete_event_sink(
        &self,
        request: Request<DeleteEventSinkRequest>,
    ) -> Result<Response<DeleteEventSinkResponse>, Status> {
        self.features.delete.grpc(request).await
    }

    async fn get_event_sink(
        &self,
        request: Request<GetEventSinkRequest>,
    ) -> Result<Response<GetEventSinkResponse>, Status> {
        self.features.get.grpc(request).await
    }

    async fn list_event_sinks(
        &self,
        request: Request<ListEventSinksRequest>,
    ) -> Result<Response<ListEventSinksResponse>, Status> {
        self.features.list.grpc(request).await
    }

    async fn import_event_sink(
        &self,
        request: Request<ImportEventSinkRequest>,
    ) -> Result<Response<ImportEventSinkResponse>, Status> {
        self.features.import.grpc(request).await
    }
}
