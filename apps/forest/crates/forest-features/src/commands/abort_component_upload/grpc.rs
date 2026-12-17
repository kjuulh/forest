use forest_grpc_interface::{AbortUploadRequest, AbortUploadResponse};
use forest_grpc_mapping::registry as wire;
use tonic::{Request, Response, Status};

use super::AbortComponentUpload;
use crate::commands::registry_support::RequireUpload;

impl AbortComponentUpload {
    pub async fn grpc(
        &self,
        request: Request<AbortUploadRequest>,
    ) -> Result<Response<AbortUploadResponse>, Status> {
        let actor = self.auth.actor(request.extensions())?;
        let req = request.into_inner();
        let upload_id = wire::upload_context_detailed(&req.upload_context)?;
        if self
            .auth
            .require_upload(&self.registry, &actor, upload_id)
            .await
            .is_ok()
        {
            self.handle(upload_id, &req.reason).await
                .inspect_err(|e| tracing::warn!(target: "forest_server::grpc::registry", "failed to abort upload: {e:#}"))
                .map_err(wire::internal_status)?;
        }
        Ok(Response::new(AbortUploadResponse {}))
    }
}
