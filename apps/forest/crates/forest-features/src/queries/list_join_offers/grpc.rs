use forest_grpc_interface::{ListJoinOffersRequest, ListJoinOffersResponse};
use forest_grpc_mapping::organisations as wire;
use tonic::{Request, Response, Status};

use super::ListJoinOffers;

impl ListJoinOffers {
    pub async fn grpc(
        &self,
        request: Request<ListJoinOffersRequest>,
    ) -> Result<Response<ListJoinOffersResponse>, Status> {
        let user_id = self.auth.actor(request.extensions())?;
        let offers = self.handle(user_id).await.map_err(wire::to_status)?;
        Ok(Response::new(ListJoinOffersResponse {
            offers: offers.into_iter().map(wire::join_offer).collect(),
        }))
    }
}
