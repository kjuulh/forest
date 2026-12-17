use forest_grpc_interface::{GetArtifactFilesRequest, GetArtifactFilesResponse};
use forest_grpc_mapping::{artifacts, error::GrpcErrorExt};
use tonic::{Request, Response, Status};

use super::GetArtifactFiles;

impl GetArtifactFiles {
    pub async fn grpc(
        &self,
        request: Request<GetArtifactFilesRequest>,
    ) -> Result<Response<GetArtifactFilesResponse>, Status> {
        let actor = self.auth.actor(request.extensions())?;
        let req = request.into_inner();
        let id = artifacts::artifact_id(&req.artifact_id)?;
        self.auth.require_artifact_access(&actor, id).await?;
        let category = artifacts::requested_category(&req);
        let files = self.handle(&id, category).await.to_internal_error()?;
        Ok(Response::new(artifacts::files_response(files)))
    }
}
