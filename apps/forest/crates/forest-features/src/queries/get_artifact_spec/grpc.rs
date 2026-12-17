use forest_grpc_interface::{GetArtifactSpecRequest, GetArtifactSpecResponse};
use forest_grpc_mapping::{artifacts, error::GrpcErrorExt};
use tonic::{Request, Response, Status};

use super::GetArtifactSpec;

impl GetArtifactSpec {
    pub async fn grpc(
        &self,
        request: Request<GetArtifactSpecRequest>,
    ) -> Result<Response<GetArtifactSpecResponse>, Status> {
        let actor = self.auth.actor(request.extensions())?;
        let req = request.into_inner();
        let id = artifacts::artifact_id(&req.artifact_id)?;
        self.auth.require_artifact_access(&actor, id).await?;
        let content = self.handle(&id).await.to_internal_error()?;
        Ok(Response::new(artifacts::spec_response(content)))
    }
}
