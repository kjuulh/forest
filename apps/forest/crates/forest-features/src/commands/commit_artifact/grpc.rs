use anyhow::Context;
use forest_grpc_interface::{CommitArtifactRequest, CommitArtifactResponse};
use forest_grpc_mapping::{artifacts, error::GrpcErrorExt};
use tonic::{Request, Response, Status};

use super::CommitArtifact;

impl CommitArtifact {
    pub async fn grpc(
        &self,
        request: Request<CommitArtifactRequest>,
    ) -> Result<Response<CommitArtifactResponse>, Status> {
        let req = request.into_inner();
        let upload_id = artifacts::commit_upload_id(&req)?;
        let id = self
            .handle(&upload_id)
            .await
            .context("commit staging")
            .to_internal_error()?;
        Ok(Response::new(artifacts::commit_response(id)))
    }
}
