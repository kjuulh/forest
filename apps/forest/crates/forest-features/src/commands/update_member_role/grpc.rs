use forest_grpc_interface::{UpdateMemberRoleRequest, UpdateMemberRoleResponse};
use forest_grpc_mapping::organisations as wire;
use tonic::{Request, Response, Status};

use super::UpdateMemberRole;

impl UpdateMemberRole {
    pub async fn grpc(
        &self,
        request: Request<UpdateMemberRoleRequest>,
    ) -> Result<Response<UpdateMemberRoleResponse>, Status> {
        let requester_id = self.auth.actor(request.extensions())?;
        let req = request.into_inner();
        let organisation_id = wire::organisation_id(&req.organisation_id)?;
        let user_id = wire::user_id(&req.user_id)?;
        let member = self
            .handle(organisation_id, user_id, &req.role, requester_id)
            .await
            .map_err(wire::to_status)?;
        Ok(Response::new(UpdateMemberRoleResponse {
            member: Some(wire::member(member)),
        }))
    }
}
