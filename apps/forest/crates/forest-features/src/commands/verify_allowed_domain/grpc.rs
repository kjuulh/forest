use forest_grpc_interface::{VerifyAllowedDomainRequest, VerifyAllowedDomainResponse};
use forest_grpc_mapping::organisations as wire;
use tonic::{Request, Response, Status};

use super::VerifyAllowedDomain;

impl VerifyAllowedDomain {
    pub async fn grpc(
        &self,
        request: Request<VerifyAllowedDomainRequest>,
    ) -> Result<Response<VerifyAllowedDomainResponse>, Status> {
        let actor = self.auth.actor(request.extensions())?;
        let req = request.into_inner();
        let organisation_id = wire::organisation_id(&req.organisation_id)?;
        self.auth
            .require_org_admin_by_id(&actor, organisation_id)
            .await?;
        let user_id = self
            .auth
            .require_domain_user(&actor, "only user actors may verify domains")?;
        let outcome = self
            .handle(organisation_id, &req.domain, user_id)
            .await
            .map_err(wire::verify_domain_status)?;
        Ok(Response::new(wire::verification(outcome)))
    }
}
