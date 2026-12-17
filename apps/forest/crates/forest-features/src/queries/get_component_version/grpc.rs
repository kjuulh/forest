use forest_grpc_interface::{GetComponentVersionRequest, GetComponentVersionResponse};
use forest_grpc_mapping::registry as wire;
use tonic::{Request, Response, Status};

use super::GetComponentVersion;

impl GetComponentVersion {
    pub async fn grpc(
        &self,
        request: Request<GetComponentVersionRequest>,
    ) -> Result<Response<GetComponentVersionResponse>, Status> {
        let actor = self.auth.actor(request.extensions())?;
        let req = request.into_inner();
        self.auth
            .require_component_read(&actor, &req.organisation, &req.name)
            .await?;

        let out = self.handle(&req.name, &req.organisation, &req.version).await
            .inspect_err(|e| tracing::warn!(target: "forest_server::grpc::registry", "failed to get component version: {e:#}"))
            .map_err(wire::internal_status)?;
        Ok(Response::new(GetComponentVersionResponse {
            component: out.map(wire::component),
        }))
    }
}
