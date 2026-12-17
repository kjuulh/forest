use forest_grpc_interface::{GetComponentManifestRequest, GetComponentManifestResponse};
use forest_grpc_mapping::registry as wire;
use tonic::{Request, Response, Status};

use super::GetComponentManifest;

impl GetComponentManifest {
    pub async fn grpc(
        &self,
        request: Request<GetComponentManifestRequest>,
    ) -> Result<Response<GetComponentManifestResponse>, Status> {
        let actor = self.auth.actor(request.extensions())?;
        let req = request.into_inner();
        self.auth
            .require_component_read(&actor, &req.organisation, &req.name)
            .await?;

        let out = self
            .handle(&req.organisation, &req.name, &req.version)
            .await
            .map_err(wire::internal_status)?;
        let manifest_json = out
            .ok_or_else(|| wire::manifest_not_found(&req.organisation, &req.name, &req.version))?;
        Ok(Response::new(GetComponentManifestResponse {
            manifest_json,
        }))
    }
}
