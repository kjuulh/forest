use forest_grpc_interface::{UploadFileRequest, UploadFileResponse};
use forest_grpc_mapping::registry as wire;
use tonic::{Request, Response, Status};

use super::UploadComponentFile;
use crate::commands::registry_support::RequireUpload;

impl UploadComponentFile {
    pub async fn grpc(
        &self,
        request: Request<UploadFileRequest>,
    ) -> Result<Response<UploadFileResponse>, Status> {
        let actor = self.auth.actor(request.extensions())?;
        let req = request.into_inner();
        let upload_id = wire::upload_context_detailed(&req.upload_context)?;
        self.auth
            .require_upload(&self.registry, &actor, upload_id)
            .await?;
        self.handle(upload_id, &req.file_path, &req.file_content).await
            .inspect_err(|e| tracing::warn!(target: "forest_server::grpc::registry", "failed to upload file: {e:#}"))
            .map_err(wire::internal_status)?;
        Ok(Response::new(UploadFileResponse {}))
    }
}
