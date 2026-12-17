use forest_grpc_interface::{environment_service_server::EnvironmentService, *};
use tonic::{Request, Response, Status};

use crate::state::EnvironmentFeatures;

pub struct EnvironmentsServer {
    pub features: EnvironmentFeatures,
}

#[async_trait::async_trait]
impl EnvironmentService for EnvironmentsServer {
    async fn create_environment(
        &self,
        request: Request<CreateEnvironmentRequest>,
    ) -> Result<Response<CreateEnvironmentResponse>, Status> {
        self.features.create.grpc(request).await
    }

    async fn update_environment(
        &self,
        request: Request<UpdateEnvironmentRequest>,
    ) -> Result<Response<UpdateEnvironmentResponse>, Status> {
        self.features.update.grpc(request).await
    }

    async fn delete_environment(
        &self,
        request: Request<DeleteEnvironmentRequest>,
    ) -> Result<Response<DeleteEnvironmentResponse>, Status> {
        self.features.delete.grpc(request).await
    }

    async fn list_environments(
        &self,
        request: Request<ListEnvironmentsRequest>,
    ) -> Result<Response<ListEnvironmentsResponse>, Status> {
        self.features.list.grpc(request).await
    }

    async fn get_environment(
        &self,
        request: Request<GetEnvironmentRequest>,
    ) -> Result<Response<GetEnvironmentResponse>, Status> {
        self.features.get.grpc(request).await
    }
}
