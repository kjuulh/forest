use forest_grpc_interface::{AddAllowedDomainRequest, AddAllowedDomainResponse};
use forest_grpc_mapping::organisations as wire;
use tonic::{Request, Response, Status};

use super::AddAllowedDomain;

impl AddAllowedDomain {
    pub async fn grpc(
        &self,
        request: Request<AddAllowedDomainRequest>,
    ) -> Result<Response<AddAllowedDomainResponse>, Status> {
        let actor = self.auth.actor(request.extensions())?;
        let req = request.into_inner();
        let organisation_id = wire::organisation_id(&req.organisation_id)?;
        self.auth
            .require_org_admin_by_id(&actor, organisation_id)
            .await?;
        let user_id = self
            .auth
            .require_domain_user(&actor, "only user actors may manage allowed domains")?;
        let policy = wire::allowed_domain_policy(&req.policy)?;
        let row = self
            .handle(organisation_id, &req.domain, policy, user_id)
            .await
            .map_err(wire::allowed_domain_status)?;
        Ok(Response::new(AddAllowedDomainResponse {
            domain: Some(wire::allowed_domain(row)),
        }))
    }
}
