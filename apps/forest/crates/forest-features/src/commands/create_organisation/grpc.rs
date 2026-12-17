use forest_grpc_interface::{CreateOrganisationRequest, CreateOrganisationResponse};
use forest_grpc_mapping::organisations as wire;
use tonic::{Request, Response, Status};

use super::CreateOrganisation;

impl CreateOrganisation {
    pub async fn grpc(
        &self,
        request: Request<CreateOrganisationRequest>,
    ) -> Result<Response<CreateOrganisationResponse>, Status> {
        let user_id = self.auth.actor(request.extensions())?;
        let req = request.into_inner();
        let id = self
            .handle(&req.name, user_id)
            .await
            .map_err(wire::to_status)?;
        Ok(Response::new(CreateOrganisationResponse {
            organisation_id: id.to_string(),
        }))
    }
}
