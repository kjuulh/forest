use forest_grpc_interface::{CreateOrgRuleSetRequest, CreateOrgRuleSetResponse};
use forest_grpc_mapping::org_rules as wire;
use tonic::{Request, Response, Status};

use super::CreateOrgRuleSet;

impl CreateOrgRuleSet {
    pub async fn grpc(
        &self,
        request: Request<CreateOrgRuleSetRequest>,
    ) -> Result<Response<CreateOrgRuleSetResponse>, Status> {
        let actor = self.auth.actor(request.extensions())?;
        let req = request.into_inner();
        let input = wire::input_from_proto(req.rule_set)?;
        self.auth
            .require_org_admin(&actor, &input.organisation)
            .await?;
        let record = self.handle(input).await.map_err(wire::write_status)?;
        Ok(Response::new(CreateOrgRuleSetResponse {
            rule_set: Some(wire::record_to_proto(record)),
        }))
    }
}
