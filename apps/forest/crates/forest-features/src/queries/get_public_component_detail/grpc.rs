use forest_grpc_interface::{GetPublicComponentDetailRequest, GetPublicComponentDetailResponse};
use forest_grpc_mapping::registry as wire;
use tonic::{Request, Response, Status};

use super::GetPublicComponentDetail;

impl GetPublicComponentDetail {
    pub async fn grpc(
        &self,
        request: Request<GetPublicComponentDetailRequest>,
    ) -> Result<Response<GetPublicComponentDetailResponse>, Status> {
        let req = request.into_inner();
        let not_found = || wire::component_not_found(&req.organisation, &req.name);
        if !self
            .auth
            .component_is_public(&req.organisation, &req.name)
            .await?
        {
            return Err(not_found());
        }
        let detail = self
            .handle(&req.organisation, &req.name)
            .await
            .map_err(wire::internal_status)?
            .ok_or_else(not_found)?;
        Ok(Response::new(wire::public_detail(wire::detail(
            &req.organisation,
            &req.name,
            detail.latest_version,
            detail.metadata,
            detail.versions,
            detail.manifest_json,
            detail.readme,
        ))))
    }
}
