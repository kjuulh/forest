use forest_grpc_interface::{GetComponentDetailRequest, GetComponentDetailResponse};
use forest_grpc_mapping::registry as wire;
use tonic::{Request, Response, Status};

use super::GetComponentDetail;

impl GetComponentDetail {
    pub async fn grpc(
        &self,
        request: Request<GetComponentDetailRequest>,
    ) -> Result<Response<GetComponentDetailResponse>, Status> {
        let actor = self.auth.optional_actor(request.extensions());
        let req = request.into_inner();
        if let Some(actor) = &actor {
            self.auth
                .require_component_read(actor, &req.organisation, &req.name)
                .await?;
        }

        let not_found = || wire::component_not_found(&req.organisation, &req.name);
        let detail = self
            .handle(&req.organisation, &req.name)
            .await
            .map_err(wire::internal_status)?
            .ok_or_else(not_found)?;
        if actor.is_none()
            && !self
                .auth
                .component_is_public(&req.organisation, &req.name)
                .await?
        {
            return Err(not_found());
        }
        Ok(Response::new(wire::detail(
            &req.organisation,
            &req.name,
            detail.latest_version,
            detail.metadata,
            detail.versions,
            detail.manifest_json,
            detail.readme,
        )))
    }
}
