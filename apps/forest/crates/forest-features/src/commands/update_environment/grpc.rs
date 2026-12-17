use forest_grpc_interface::{UpdateEnvironmentRequest, UpdateEnvironmentResponse};
use forest_grpc_mapping::environments as wire;
use tonic::{Request, Response, Status};

use super::UpdateEnvironment;

impl UpdateEnvironment {
    pub async fn grpc(
        &self,
        request: Request<UpdateEnvironmentRequest>,
    ) -> Result<Response<UpdateEnvironmentResponse>, Status> {
        let actor = self.auth.actor(request.extensions())?;
        let req = request.into_inner();
        let id = wire::parse_id(&req.id)?;
        let organisation = self
            .environments
            .organisation_by_id(&id)
            .await
            .map_err(|e| wire::to_status(e, "lookup failed"))?;
        self.auth.require_org_member(&actor, &organisation).await?;

        let record = self
            .handle(&id, req.description.as_deref(), req.sort_order)
            .await
            .map_err(|e| wire::to_status(e, "update environment"))?;

        Ok(Response::new(UpdateEnvironmentResponse {
            environment: Some(wire::to_proto(record)),
        }))
    }
}
