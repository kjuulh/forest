use forest_grpc_interface as pb;
use forest_grpc_mapping::{destinations as wire, error::legacy_internal_status};
use tonic::{Request, Response, Status};

use super::{MoveDestinationMetadataToSecret, MoveMetadataError};

impl MoveDestinationMetadataToSecret {
    pub async fn grpc(
        &self,
        request: Request<pb::MoveDestinationMetadataToSecretRequest>,
    ) -> Result<Response<pb::MoveDestinationMetadataToSecretResponse>, Status> {
        let actor = self.auth.actor(request.extensions())?;
        let req = request.into_inner();
        if req.organisation.is_empty() || req.name.is_empty() || req.key.is_empty() {
            return Err(Status::invalid_argument(
                "organisation, destination name and key are required",
            ));
        }
        self.auth
            .require_org_admin(&actor, &req.organisation)
            .await?;
        let (reference, version) = self
            .handle(
                &actor,
                &req.organisation,
                &req.name,
                &req.key,
                &req.secret,
                req.overwrite,
            )
            .await
            .map_err(to_status)?;
        Ok(Response::new(wire::moved(reference, version)))
    }
}

fn to_status(error: MoveMetadataError) -> Status {
    match error {
        MoveMetadataError::Metadata(e) => wire::metadata_error(e),
        MoveMetadataError::Secret(status) => status,
        MoveMetadataError::Precondition(message) => Status::failed_precondition(message),
        MoveMetadataError::Replace(e) => legacy_internal_status(e),
    }
}
