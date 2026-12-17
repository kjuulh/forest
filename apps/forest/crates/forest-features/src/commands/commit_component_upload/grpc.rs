use forest_grpc_interface::{CommitUploadRequest, CommitUploadResponse};
use forest_grpc_mapping::registry as wire;
use tonic::{Request, Response, Status};

use super::CommitComponentUpload;
use crate::commands::registry_support::RequireUpload;

impl CommitComponentUpload {
    pub async fn grpc(
        &self,
        request: Request<CommitUploadRequest>,
    ) -> Result<Response<CommitUploadResponse>, Status> {
        let actor = self.auth.actor(request.extensions())?;
        let req = request.into_inner();
        let upload_id = wire::upload_context_detailed(&req.upload_context)?;
        self.auth
            .require_upload(&self.registry, &actor, upload_id)
            .await?;
        self.handle(upload_id).await
            .inspect_err(|e| tracing::warn!(target: "forest_server::grpc::registry", "failed to commit upload: {e:#}"))
            .map_err(wire::internal_status)?;
        Ok(Response::new(CommitUploadResponse {}))
    }
}
