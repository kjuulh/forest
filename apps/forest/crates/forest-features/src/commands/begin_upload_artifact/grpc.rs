use anyhow::Context;
use forest_grpc_interface::{BeginUploadArtifactRequest, BeginUploadArtifactResponse};
use forest_grpc_mapping::{artifacts, error::GrpcErrorExt};
use tonic::{Request, Response, Status};

use super::BeginUploadArtifact;

impl BeginUploadArtifact {
    pub async fn grpc(
        &self,
        request: Request<BeginUploadArtifactRequest>,
    ) -> Result<Response<BeginUploadArtifactResponse>, Status> {
        let actor = self.auth.actor(request.extensions())?;
        let _req = request.into_inner();
        let id = self
            .handle(&actor)
            .await
            .context("create staging entry")
            .to_internal_error()?;
        Ok(Response::new(artifacts::begin_upload_response(id)))
    }
}
