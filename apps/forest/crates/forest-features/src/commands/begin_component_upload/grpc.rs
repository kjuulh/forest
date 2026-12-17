use forest_grpc_interface::{BeginUploadRequest, BeginUploadResponse};
use forest_grpc_mapping::registry as wire;
use tonic::{Request, Response, Status};

use super::BeginComponentUpload;

impl BeginComponentUpload {
    pub async fn grpc(
        &self,
        request: Request<BeginUploadRequest>,
    ) -> Result<Response<BeginUploadResponse>, Status> {
        let actor = self.auth.actor(request.extensions())?;
        let req = request.into_inner();
        self.auth
            .require_component_publish(&actor, &req.organisation)
            .await?;
        let id = self.handle(&req.organisation, &req.name, &req.version).await
            .inspect_err(|e| tracing::warn!(target: "forest_server::grpc::registry", "failed to begin upload: {e:#}"))
            .map_err(wire::internal_status)?;
        Ok(Response::new(wire::upload_started(id)))
    }
}
