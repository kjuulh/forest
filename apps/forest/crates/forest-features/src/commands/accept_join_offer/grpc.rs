use forest_grpc_interface::{AcceptJoinOfferRequest, AcceptJoinOfferResponse};
use forest_grpc_mapping::organisations as wire;
use tonic::{Request, Response, Status};

use super::AcceptJoinOffer;

impl AcceptJoinOffer {
    pub async fn grpc(
        &self,
        request: Request<AcceptJoinOfferRequest>,
    ) -> Result<Response<AcceptJoinOfferResponse>, Status> {
        let user_id = self.auth.actor(request.extensions())?;
        let req = request.into_inner();
        let organisation_id = wire::organisation_id(&req.organisation_id)?;
        let member = self
            .handle(user_id, organisation_id)
            .await
            .map_err(wire::accept_offer_status)?;
        Ok(Response::new(AcceptJoinOfferResponse {
            member: Some(wire::member(member)),
        }))
    }
}
