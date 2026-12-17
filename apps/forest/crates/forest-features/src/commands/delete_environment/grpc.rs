use forest_grpc_interface::{DeleteEnvironmentRequest, DeleteEnvironmentResponse};
use forest_grpc_mapping::environments as wire;
use tonic::{Request, Response, Status};

use super::DeleteEnvironment;

impl DeleteEnvironment {
    pub async fn grpc(
        &self,
        request: Request<DeleteEnvironmentRequest>,
    ) -> Result<Response<DeleteEnvironmentResponse>, Status> {
        let actor = self.auth.actor(request.extensions())?;
        let req = request.into_inner();
        let id = wire::parse_id(&req.id)?;
        let organisation = self
            .environments
            .organisation_by_id(&id)
            .await
            .map_err(|e| wire::to_status(e, "lookup failed"))?;
        self.auth.require_org_member(&actor, &organisation).await?;

        self.handle(&id)
            .await
            .map_err(|e| wire::to_status(e, "delete environment"))?;

        Ok(Response::new(DeleteEnvironmentResponse {}))
    }
}
