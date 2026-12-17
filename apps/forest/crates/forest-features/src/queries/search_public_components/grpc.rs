use forest_grpc_interface::{SearchPublicComponentsRequest, SearchPublicComponentsResponse};
use forest_grpc_mapping::registry as wire;
use tonic::{Request, Response, Status};

use super::SearchPublicComponents;

impl SearchPublicComponents {
    pub async fn grpc(
        &self,
        request: Request<SearchPublicComponentsRequest>,
    ) -> Result<Response<SearchPublicComponentsResponse>, Status> {
        let req = request.into_inner();
        let (rows, total_count) = self
            .handle(&req.query, &req.organisation, req.page, req.page_size)
            .await
            .map_err(wire::internal_status)?;
        Ok(Response::new(SearchPublicComponentsResponse {
            components: rows.into_iter().map(wire::summary).collect(),
            total_count,
        }))
    }
}
