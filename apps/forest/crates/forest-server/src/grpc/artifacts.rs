use forest_grpc_interface::{artifact_service_server::ArtifactService, *};
use tonic::{Request, Response, Status, Streaming};

use crate::state::ArtifactFeatures;

pub(super) struct ArtifactServer {
    pub features: ArtifactFeatures,
}

#[tonic::async_trait]
impl ArtifactService for ArtifactServer {
    async fn begin_upload_artifact(
        &self,
        request: Request<BeginUploadArtifactRequest>,
    ) -> Result<Response<BeginUploadArtifactResponse>, Status> {
        self.features.begin_upload_artifact.grpc(request).await
    }

    async fn upload_artifact(
        &self,
        request: Request<Streaming<UploadArtifactRequest>>,
    ) -> Result<Response<UploadArtifactResponse>, Status> {
        self.features.upload_artifact.grpc(request).await
    }

    async fn commit_artifact(
        &self,
        request: Request<CommitArtifactRequest>,
    ) -> Result<Response<CommitArtifactResponse>, Status> {
        self.features.commit_artifact.grpc(request).await
    }

    async fn get_artifact_spec(
        &self,
        request: Request<GetArtifactSpecRequest>,
    ) -> Result<Response<GetArtifactSpecResponse>, Status> {
        self.features.get_artifact_spec.grpc(request).await
    }

    async fn get_artifact_files(
        &self,
        request: Request<GetArtifactFilesRequest>,
    ) -> Result<Response<GetArtifactFilesResponse>, Status> {
        self.features.get_artifact_files.grpc(request).await
    }
}
