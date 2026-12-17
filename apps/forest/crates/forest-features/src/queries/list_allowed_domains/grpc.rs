use forest_grpc_interface::{ListAllowedDomainsRequest, ListAllowedDomainsResponse};
use forest_grpc_mapping::organisations as wire;
use tonic::{Request, Response, Status};

use super::ListAllowedDomains;

impl ListAllowedDomains {
    pub async fn grpc(
        &self,
        request: Request<ListAllowedDomainsRequest>,
    ) -> Result<Response<ListAllowedDomainsResponse>, Status> {
        let actor = self.auth.actor(request.extensions())?;
        let req = request.into_inner();
        let organisation_id = wire::organisation_id(&req.organisation_id)?;
        self.auth
            .require_org_member_by_id(&actor, organisation_id)
            .await?;
        let domains = self
            .handle(organisation_id)
            .await
            .map_err(wire::to_status)?;
        Ok(Response::new(ListAllowedDomainsResponse {
            domains: domains.into_iter().map(wire::allowed_domain).collect(),
        }))
    }
}
