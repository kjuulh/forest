use forest_grpc_interface::{ListMyOrganisationsRequest, ListMyOrganisationsResponse};
use forest_grpc_mapping::organisations as wire;
use tonic::{Request, Response, Status};

use super::ListMyOrganisations;

impl ListMyOrganisations {
    pub async fn grpc(
        &self,
        request: Request<ListMyOrganisationsRequest>,
    ) -> Result<Response<ListMyOrganisationsResponse>, Status> {
        let user_id = self.auth.actor(request.extensions())?;
        let req = request.into_inner();
        let role = (!req.role.is_empty()).then_some(req.role.as_str());
        let rows = self.handle(user_id, role).await.map_err(wire::to_status)?;
        Ok(Response::new(wire::list_my_organisations(rows)))
    }
}
