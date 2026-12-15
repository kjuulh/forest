//! The tonic service: one delegating line per RPC. The work lives in `forest-features`, and the
//! feature group is built once, where the service is mounted.

use forest_grpc_interface::{
    CreateTriggerRequest, CreateTriggerResponse, DeleteTriggerRequest, DeleteTriggerResponse,
    ListTriggersRequest, ListTriggersResponse, UpdateTriggerRequest, UpdateTriggerResponse,
    trigger_service_server::TriggerService,
};
use tonic::{Request, Response, Status};

use crate::state::TriggerFeatures;

pub struct TriggersServer {
    pub features: TriggerFeatures,
}

#[async_trait::async_trait]
impl TriggerService for TriggersServer {
    async fn create_trigger(
        &self,
        request: Request<CreateTriggerRequest>,
    ) -> Result<Response<CreateTriggerResponse>, Status> {
        self.features.create.grpc(request).await
    }

    async fn update_trigger(
        &self,
        request: Request<UpdateTriggerRequest>,
    ) -> Result<Response<UpdateTriggerResponse>, Status> {
        self.features.update.grpc(request).await
    }

    async fn delete_trigger(
        &self,
        request: Request<DeleteTriggerRequest>,
    ) -> Result<Response<DeleteTriggerResponse>, Status> {
        self.features.delete.grpc(request).await
    }

    async fn list_triggers(
        &self,
        request: Request<ListTriggersRequest>,
    ) -> Result<Response<ListTriggersResponse>, Status> {
        self.features.list.grpc(request).await
    }
}
