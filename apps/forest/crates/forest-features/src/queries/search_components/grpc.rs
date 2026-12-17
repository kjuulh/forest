use forest_grpc_interface::{SearchComponentsRequest, SearchComponentsResponse};
use forest_grpc_mapping::registry as wire;
use tonic::{Request, Response, Status};

use super::SearchComponents;

impl SearchComponents {
    pub async fn grpc(
        &self,
        request: Request<SearchComponentsRequest>,
    ) -> Result<Response<SearchComponentsResponse>, Status> {
        let actor = self.auth.optional_actor(request.extensions());
        let req = request.into_inner();
        let (rows, total_count) = self
            .handle(
                actor.as_ref(),
                &req.query,
                &req.organisation,
                req.page,
                req.page_size,
            )
            .await
            .map_err(wire::internal_status)?;
        Ok(Response::new(SearchComponentsResponse {
            components: rows.into_iter().map(wire::summary).collect(),
            total_count,
        }))
    }
}
