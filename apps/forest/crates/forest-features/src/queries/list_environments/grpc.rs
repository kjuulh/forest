use forest_grpc_interface::{ListEnvironmentsRequest, ListEnvironmentsResponse};
use forest_grpc_mapping::environments as wire;
use tonic::{Request, Response, Status};

use super::ListEnvironments;

impl ListEnvironments {
    pub async fn grpc(
        &self,
        request: Request<ListEnvironmentsRequest>,
    ) -> Result<Response<ListEnvironmentsResponse>, Status> {
        let actor = self.auth.actor(request.extensions())?;
        let req = request.into_inner();
        self.auth
            .require_org_member(&actor, &req.organisation)
            .await?;

        let record = self
            .handle(&req.organisation)
            .await
            .map_err(|e| wire::to_status(e, "list environments"))?;

        Ok(Response::new(ListEnvironmentsResponse {
            environments: record.into_iter().map(wire::to_proto).collect(),
        }))
    }
}
