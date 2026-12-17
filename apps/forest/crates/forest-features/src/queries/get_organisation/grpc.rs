use forest_grpc_interface::{GetOrganisationRequest, GetOrganisationResponse};
use forest_grpc_mapping::organisations as wire;
use tonic::{Request, Response, Status};

use super::GetOrganisation;

impl GetOrganisation {
    pub async fn grpc(
        &self,
        request: Request<GetOrganisationRequest>,
    ) -> Result<Response<GetOrganisationResponse>, Status> {
        let req = request.into_inner();
        let row = self
            .handle(wire::lookup(req.identifier)?)
            .await
            .map_err(wire::to_status)?;
        Ok(Response::new(GetOrganisationResponse {
            organisation: Some(wire::required_organisation(row)?),
        }))
    }
}
