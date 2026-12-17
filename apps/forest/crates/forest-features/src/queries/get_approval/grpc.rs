use forest_grpc_interface::{GetApprovalRequest, GetApprovalResponse};
use forest_grpc_mapping::{approvals as wire, error::GrpcErrorExt};
use tonic::{Request, Response, Status};

use super::GetApproval;

impl GetApproval {
    pub async fn grpc(
        &self,
        request: Request<GetApprovalRequest>,
    ) -> Result<Response<GetApprovalResponse>, Status> {
        let actor = self.auth.actor(request.extensions())?;
        let req = request.into_inner();
        self.auth
            .require_org_member(&actor, &req.organisation)
            .await?;
        let row = self
            .handle(&req.organisation, &req.id)
            .await
            .to_internal_error()?
            .ok_or_else(wire::approval_not_found)?;
        Ok(Response::new(GetApprovalResponse {
            approval: Some(wire::approval(row, self.resolve_author)),
        }))
    }
}
