use forest_grpc_interface::{GetReleaseHealthRequest, GetReleaseHealthResponse};
use forest_grpc_mapping::release_health as wire;
use tonic::{Request, Response, Status};

use super::GetReleaseHealth;

impl GetReleaseHealth {
    pub async fn grpc(
        &self,
        request: Request<GetReleaseHealthRequest>,
    ) -> Result<Response<GetReleaseHealthResponse>, Status> {
        let actor = self.auth.actor(request.extensions())?;
        let req = request.into_inner();
        let release_intent_id = wire::parse_id("release_intent_id", &req.release_intent_id)?;
        self.auth
            .require_intent_access(&actor, release_intent_id)
            .await?;

        let (rows, status) = self
            .handle(release_intent_id)
            .await
            .map_err(wire::get_status)?;
        Ok(Response::new(wire::release_health(rows, status)))
    }
}
