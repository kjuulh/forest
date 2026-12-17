use forest_grpc_interface::{GetVisibilityRequest, GetVisibilityResponse};
use forest_grpc_mapping::organisations as wire;
use tonic::{Request, Response, Status};

use super::GetVisibility;

impl GetVisibility {
    pub async fn grpc(
        &self,
        request: Request<GetVisibilityRequest>,
    ) -> Result<Response<GetVisibilityResponse>, Status> {
        let actor = self.auth.actor(request.extensions())?;
        let req = request.into_inner();
        self.auth
            .require_org_member(&actor, &req.organisation)
            .await?;
        let visibility = self
            .handle(&req.organisation, req.project.as_deref())
            .await
            .map_err(wire::get_visibility_status)?;
        let can_change = self
            .auth
            .can_change_visibility(&actor, &req.organisation)
            .await?;
        Ok(Response::new(wire::visibility(visibility, can_change)))
    }
}
