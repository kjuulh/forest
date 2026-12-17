use forest_grpc_interface::{UnpublishVersionRequest, UnpublishVersionResponse};
use forest_grpc_mapping::registry as wire;
use tonic::{Request, Response, Status};

use super::UnpublishComponentVersion;

impl UnpublishComponentVersion {
    pub async fn grpc(
        &self,
        request: Request<UnpublishVersionRequest>,
    ) -> Result<Response<UnpublishVersionResponse>, Status> {
        let actor = self.auth.actor(request.extensions())?;
        let req = request.into_inner();
        self.auth
            .require_component_publish(&actor, &req.organisation)
            .await?;
        let unpublished = self.handle(&req.organisation, &req.name, &req.version, &format!("{:?}", actor), wire::unpublish_reason(&req)).await
            .inspect_err(|e| tracing::warn!(target: "forest_server::grpc::registry", "failed to unpublish version: {e:#}"))
            .map_err(wire::internal_status)?;
        Ok(Response::new(wire::version_unpublished(unpublished)))
    }
}
