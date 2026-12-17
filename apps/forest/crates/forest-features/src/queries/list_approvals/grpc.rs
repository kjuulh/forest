use forest_grpc_interface::{ListApprovalsRequest, ListApprovalsResponse};
use forest_grpc_mapping::{approvals as wire, error::GrpcErrorExt};
use tonic::{Request, Response, Status};

use super::ListApprovals;

impl ListApprovals {
    pub async fn grpc(
        &self,
        request: Request<ListApprovalsRequest>,
    ) -> Result<Response<ListApprovalsResponse>, Status> {
        let actor = self.auth.actor(request.extensions())?;
        let req = request.into_inner();
        self.auth
            .require_org_member(&actor, &req.organisation)
            .await?;
        let (organisation, filter) = wire::approval_filter(req)?;
        let rows = self
            .handle(&organisation, filter)
            .await
            .to_internal_error()?;
        Ok(Response::new(ListApprovalsResponse {
            approvals: rows
                .into_iter()
                .map(|row| wire::approval(row, self.resolve_author))
                .collect(),
        }))
    }
}
