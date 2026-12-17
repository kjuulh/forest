use forest_grpc_interface::{
    CreateReleasePipelineRequest, CreateReleasePipelineResponse, DeleteReleasePipelineRequest,
    DeleteReleasePipelineResponse, ListReleasePipelinesRequest, ListReleasePipelinesResponse,
    UpdateReleasePipelineRequest, UpdateReleasePipelineResponse,
    release_pipeline_service_server::ReleasePipelineService,
};
use tonic::{Request, Response, Status};

use crate::state::ReleasePipelineFeatures;

pub(crate) struct ReleasePipelinesServer {
    pub features: ReleasePipelineFeatures,
}

#[async_trait::async_trait]
impl ReleasePipelineService for ReleasePipelinesServer {
    async fn create_release_pipeline(
        &self,
        request: Request<CreateReleasePipelineRequest>,
    ) -> Result<Response<CreateReleasePipelineResponse>, Status> {
        self.features.create.grpc(request).await
    }

    async fn update_release_pipeline(
        &self,
        request: Request<UpdateReleasePipelineRequest>,
    ) -> Result<Response<UpdateReleasePipelineResponse>, Status> {
        self.features.update.grpc(request).await
    }

    async fn delete_release_pipeline(
        &self,
        request: Request<DeleteReleasePipelineRequest>,
    ) -> Result<Response<DeleteReleasePipelineResponse>, Status> {
        self.features.delete.grpc(request).await
    }

    async fn list_release_pipelines(
        &self,
        request: Request<ListReleasePipelinesRequest>,
    ) -> Result<Response<ListReleasePipelinesResponse>, Status> {
        self.features.list.grpc(request).await
    }
}
