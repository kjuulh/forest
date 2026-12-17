use forest_grpc_interface::{GetComponentRequest, GetComponentResponse};
use forest_grpc_mapping::registry as wire;
use tonic::{Request, Response, Status};

use super::GetComponent;

impl GetComponent {
    #[tracing::instrument(
        name = "get_component",
        target = "forest_server::grpc::registry",
        skip(self),
        level = "trace"
    )]
    pub async fn grpc(
        &self,
        request: Request<GetComponentRequest>,
    ) -> Result<Response<GetComponentResponse>, Status> {
        tracing::info!(target: "forest_server::grpc::registry", "get component");
        let actor = self.auth.actor(request.extensions())?;
        let req = request.into_inner();
        self.auth
            .require_component_read(&actor, &req.organisation, &req.name)
            .await?;

        let out = self.handle(&req.name, &req.organisation).await
            .inspect_err(|e| tracing::warn!(target: "forest_server::grpc::registry", "failed to get component: {e:#}"))
            .map_err(wire::internal_status)?;
        Ok(Response::new(GetComponentResponse {
            component: out.map(wire::component),
        }))
    }
}
