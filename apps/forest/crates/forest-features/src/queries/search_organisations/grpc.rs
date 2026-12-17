use forest_grpc_interface::{SearchOrganisationsRequest, SearchOrganisationsResponse};
use forest_grpc_mapping::organisations as wire;
use tonic::{Request, Response, Status};

use super::SearchOrganisations;

impl SearchOrganisations {
    pub async fn grpc(
        &self,
        request: Request<SearchOrganisationsRequest>,
    ) -> Result<Response<SearchOrganisationsResponse>, Status> {
        let req = request.into_inner();
        let page = wire::Pagination::new(req.page_size, &req.page_token);
        let result = self
            .handle(&req.query, page.limit, page.offset)
            .await
            .map_err(wire::to_status)?;
        Ok(Response::new(page.organisations(result)))
    }
}
