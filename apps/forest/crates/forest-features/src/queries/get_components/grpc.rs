use forest_grpc_interface::{GetComponentsRequest, GetComponentsResponse};
use tonic::{Request, Response, Status};

use super::GetComponents;

impl GetComponents {
    pub async fn grpc(
        &self,
        request: Request<GetComponentsRequest>,
    ) -> Result<Response<GetComponentsResponse>, Status> {
        let _actor = self.auth.actor(request.extensions())?;
        let _request = request.into_inner();
        Ok(Response::new(GetComponentsResponse {}))
    }
}
