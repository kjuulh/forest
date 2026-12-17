use forest_grpc_interface::{CreateEnvironmentRequest, CreateEnvironmentResponse};
use forest_grpc_mapping::environments as wire;
use tonic::{Request, Response, Status};

use super::CreateEnvironment;

impl CreateEnvironment {
    pub async fn grpc(
        &self,
        request: Request<CreateEnvironmentRequest>,
    ) -> Result<Response<CreateEnvironmentResponse>, Status> {
        let actor = self.auth.actor(request.extensions())?;
        let req = request.into_inner();
        self.auth
            .require_org_member(&actor, &req.organisation)
            .await?;

        let record = self
            .handle(
                req.organisation,
                req.name,
                req.description.as_deref(),
                req.sort_order,
            )
            .await
            .map_err(|e| wire::to_status(e, "create environment"))?;

        Ok(Response::new(CreateEnvironmentResponse {
            environment: Some(wire::to_proto(record)),
        }))
    }
}
