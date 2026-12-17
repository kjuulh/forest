use anyhow::Context;
use forest_grpc_interface as pb;
use forest_grpc_mapping::{destinations as wire, error::GrpcErrorExt};
use tonic::{Request, Response, Status};

use super::GetDestinations;

impl GetDestinations {
    pub async fn grpc(
        &self,
        request: Request<pb::GetDestinationsRequest>,
    ) -> Result<Response<pb::GetDestinationsResponse>, Status> {
        tracing::debug!(target: "forest_server::grpc::destinations", "get destinations");
        let actor = self.auth.actor(request.extensions())?;
        let req = request.into_inner();
        self.auth
            .require_org_member(&actor, &req.organisation)
            .await?;
        let destinations = self
            .handle(&req.organisation)
            .await
            .context("failed to find destinations")
            .to_internal_error()?;
        Ok(Response::new(wire::listed(destinations)))
    }
}
