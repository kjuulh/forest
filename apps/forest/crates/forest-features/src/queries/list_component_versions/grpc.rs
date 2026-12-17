use forest_grpc_interface::{ListComponentVersionsRequest, ListComponentVersionsResponse};
use forest_grpc_mapping::registry as wire;
use tonic::{Request, Response, Status};

use super::ListComponentVersions;

impl ListComponentVersions {
    pub async fn grpc(
        &self,
        request: Request<ListComponentVersionsRequest>,
    ) -> Result<Response<ListComponentVersionsResponse>, Status> {
        let actor = self.auth.actor(request.extensions())?;
        let req = request.into_inner();
        self.auth
            .require_component_read(&actor, &req.organisation, &req.name)
            .await?;

        let out = self
            .handle(&req.organisation, &req.name)
            .await
            .map_err(wire::internal_status)?;
        Ok(Response::new(ListComponentVersionsResponse {
            versions: out.into_iter().map(wire::version).collect(),
        }))
    }
}
