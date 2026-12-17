use forest_grpc_interface::{UploadArtifactRequest, UploadArtifactResponse};
use forest_grpc_mapping::{artifacts, error::GrpcErrorExt};
use futures::StreamExt;
use tonic::{Request, Response, Status, Streaming};

use super::UploadArtifact;

impl UploadArtifact {
    pub async fn grpc(
        &self,
        request: Request<Streaming<UploadArtifactRequest>>,
    ) -> Result<Response<UploadArtifactResponse>, Status> {
        let mut req = request.into_inner();
        while let Some(msg) = req.next().await.transpose().inspect_err(
            |e| tracing::warn!(target: "forest_server::grpc::artifacts", "had error: {}", e),
        )? {
            tracing::info!(target: "forest_server::grpc::artifacts", "uploading file: file_name: {} (category: {})", msg.file_name, msg.category);
            let (id, file) = artifacts::upload_file(&msg)?;
            self.handle(&id, file).await.to_internal_error()?;
        }
        Ok(Response::new(UploadArtifactResponse {}))
    }
}
