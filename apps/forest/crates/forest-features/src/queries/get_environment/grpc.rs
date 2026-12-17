use forest_grpc_interface::{GetEnvironmentRequest, GetEnvironmentResponse};
use forest_grpc_mapping::environments as wire;
use tonic::{Request, Response, Status};

use super::GetEnvironment;

impl GetEnvironment {
    pub async fn grpc(
        &self,
        request: Request<GetEnvironmentRequest>,
    ) -> Result<Response<GetEnvironmentResponse>, Status> {
        let actor = self.auth.actor(request.extensions())?;
        let req = request.into_inner();

        // Checking membership first would change the missing-row response for outsiders.
        let record = self
            .locate(wire::lookup(req.identifier)?)
            .await
            .map_err(|e| wire::to_status(e, "get environment"))?;
        if let Some(record) = &record {
            self.auth
                .require_org_member(&actor, &record.organisation)
                .await?;
        }
        let record = self
            .handle(record)
            .map_err(|e| wire::to_status(e, "get environment"))?;

        Ok(Response::new(GetEnvironmentResponse {
            environment: Some(wire::to_proto(record)),
        }))
    }
}
