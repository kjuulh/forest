use anyhow::Context;
use forest_grpc_interface as pb;
use forest_grpc_mapping::{destinations as wire, error::GrpcErrorExt};
use tonic::{Request, Response, Status};

use super::DeleteDestination;

impl DeleteDestination {
    pub async fn grpc(
        &self,
        request: Request<pb::DeleteDestinationRequest>,
    ) -> Result<Response<pb::DeleteDestinationResponse>, Status> {
        let actor = self.auth.actor(request.extensions())?;
        let req = request.into_inner();
        if req.organisation.is_empty() {
            return Err(Status::invalid_argument("organisation is required"));
        }
        self.auth
            .require_org_member(&actor, &req.organisation)
            .await?;
        if let Some(existing) = wire::lookup(
            self.destinations
                .get_by_name(&req.organisation, &req.name)
                .await,
        )? && self
            .metadata
            .policy()
            .has_phase_credentials(&existing.metadata)
        {
            self.auth
                .require_org_admin(&actor, &req.organisation)
                .await?;
        }
        self.handle(&req.organisation, &req.name)
            .await
            .context("delete destination")
            .to_internal_error()?;
        Ok(Response::new(pb::DeleteDestinationResponse {}))
    }
}
