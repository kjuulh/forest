use forest_grpc_interface as pb;
use forest_grpc_mapping::destinations as wire;
use tonic::{Request, Response, Status};

use super::RevealDestinationMetadata;

impl RevealDestinationMetadata {
    pub async fn grpc(
        &self,
        request: Request<pb::RevealDestinationMetadataRequest>,
    ) -> Result<Response<pb::RevealDestinationMetadataResponse>, Status> {
        let actor = self.auth.actor(request.extensions())?;
        let req = request.into_inner();
        if req.organisation.is_empty() {
            return Err(Status::invalid_argument("organisation is required"));
        }
        if req.key.is_empty() {
            return Err(Status::invalid_argument("key is required"));
        }
        self.auth
            .require_org_member(&actor, &req.organisation)
            .await?;
        let value = self
            .handle(&req.organisation, &req.name, &req.key)
            .await
            .map_err(wire::metadata_error)?;
        Ok(Response::new(wire::revealed(req.key, value)))
    }
}
