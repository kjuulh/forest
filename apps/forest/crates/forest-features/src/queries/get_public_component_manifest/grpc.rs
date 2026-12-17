use forest_grpc_interface::{
    GetPublicComponentManifestRequest, GetPublicComponentManifestResponse,
};
use forest_grpc_mapping::registry as wire;
use tonic::{Request, Response, Status};

use super::GetPublicComponentManifest;

impl GetPublicComponentManifest {
    pub async fn grpc(
        &self,
        request: Request<GetPublicComponentManifestRequest>,
    ) -> Result<Response<GetPublicComponentManifestResponse>, Status> {
        let req = request.into_inner();
        let not_found = || wire::manifest_not_found(&req.organisation, &req.name, &req.version);
        if !self
            .auth
            .component_is_public(&req.organisation, &req.name)
            .await?
        {
            return Err(not_found());
        }
        let manifest_json = self
            .handle(&req.organisation, &req.name, &req.version)
            .await
            .map_err(wire::internal_status)?
            .ok_or_else(not_found)?;
        Ok(Response::new(GetPublicComponentManifestResponse {
            manifest_json,
        }))
    }
}
