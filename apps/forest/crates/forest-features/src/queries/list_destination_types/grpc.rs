use forest_grpc_interface as pb;
use forest_grpc_mapping::destinations as wire;
use tonic::{Request, Response, Status};

use super::ListDestinationTypes;

impl ListDestinationTypes {
    pub async fn grpc(
        &self,
        _request: Request<pb::ListDestinationTypesRequest>,
    ) -> Result<Response<pb::ListDestinationTypesResponse>, Status> {
        Ok(Response::new(wire::types(self.handle())))
    }
}
