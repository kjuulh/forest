use forest_grpc_interface::{DeleteOrgRuleSetRequest, DeleteOrgRuleSetResponse};
use forest_grpc_mapping::error::legacy_internal_status;
use tonic::{Request, Response, Status};

use super::DeleteOrgRuleSet;

impl DeleteOrgRuleSet {
    pub async fn grpc(
        &self,
        request: Request<DeleteOrgRuleSetRequest>,
    ) -> Result<Response<DeleteOrgRuleSetResponse>, Status> {
        let actor = self.auth.actor(request.extensions())?;
        let req = request.into_inner();
        self.auth
            .require_org_admin(&actor, &req.organisation)
            .await?;
        self.handle(req.organisation, req.name)
            .await
            .map_err(legacy_internal_status)?;
        Ok(Response::new(DeleteOrgRuleSetResponse {}))
    }
}
