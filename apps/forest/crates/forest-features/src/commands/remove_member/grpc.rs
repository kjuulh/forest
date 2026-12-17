use forest_grpc_interface::{RemoveMemberRequest, RemoveMemberResponse};
use forest_grpc_mapping::organisations as wire;
use tonic::{Request, Response, Status};

use super::RemoveMember;

impl RemoveMember {
    pub async fn grpc(
        &self,
        request: Request<RemoveMemberRequest>,
    ) -> Result<Response<RemoveMemberResponse>, Status> {
        let requester_id = self.auth.actor(request.extensions())?;
        let req = request.into_inner();
        let organisation_id = wire::organisation_id(&req.organisation_id)?;
        let user_id = wire::user_id(&req.user_id)?;
        self.handle(organisation_id, user_id, requester_id)
            .await
            .map_err(wire::to_status)?;
        Ok(Response::new(RemoveMemberResponse {}))
    }
}
