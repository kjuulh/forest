use forest_grpc_interface::{ListMembersRequest, ListMembersResponse};
use forest_grpc_mapping::organisations as wire;
use tonic::{Request, Response, Status};

use super::ListMembers;

impl ListMembers {
    pub async fn grpc(
        &self,
        request: Request<ListMembersRequest>,
    ) -> Result<Response<ListMembersResponse>, Status> {
        let actor = self.auth.actor(request.extensions())?;
        let req = request.into_inner();
        let organisation_id = wire::organisation_id(&req.organisation_id)?;
        self.auth
            .require_org_member_by_id(&actor, organisation_id)
            .await?;
        let page = wire::Pagination::new(req.page_size, &req.page_token);
        let result = self
            .handle(organisation_id, page.limit, page.offset)
            .await
            .map_err(wire::to_status)?;
        Ok(Response::new(page.members(result)))
    }
}
