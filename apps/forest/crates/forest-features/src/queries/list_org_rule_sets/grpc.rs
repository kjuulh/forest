use forest_grpc_interface::{ListOrgRuleSetsRequest, ListOrgRuleSetsResponse};
use forest_grpc_mapping::{error::legacy_internal_status, org_rules::record_to_proto};
use tonic::{Request, Response, Status};

use super::ListOrgRuleSets;

impl ListOrgRuleSets {
    pub async fn grpc(
        &self,
        request: Request<ListOrgRuleSetsRequest>,
    ) -> Result<Response<ListOrgRuleSetsResponse>, Status> {
        let actor = self.auth.actor(request.extensions())?;
        let req = request.into_inner();
        self.auth
            .require_org_member(&actor, &req.organisation)
            .await?;
        let records = self
            .handle(&req.organisation)
            .await
            .map_err(legacy_internal_status)?;
        Ok(Response::new(ListOrgRuleSetsResponse {
            rule_sets: records.into_iter().map(record_to_proto).collect(),
        }))
    }
}
