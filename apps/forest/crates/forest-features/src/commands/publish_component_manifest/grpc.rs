use forest_grpc_interface::{PublishManifestRequest, PublishManifestResponse};
use forest_grpc_mapping::registry as wire;
use tonic::{Request, Response, Status};

use super::PublishComponentManifest;
use crate::commands::registry_support::RequireUpload;

impl PublishComponentManifest {
    pub async fn grpc(
        &self,
        request: Request<PublishManifestRequest>,
    ) -> Result<Response<PublishManifestResponse>, Status> {
        let actor = self.auth.actor(request.extensions())?;
        let req = request.into_inner();
        let upload_id = wire::upload_context(&req.upload_context)?;
        self.auth
            .require_upload(&self.registry, &actor, upload_id)
            .await?;
        self.handle(upload_id, req.manifest_json)
            .await
            .map_err(wire::internal_status)?;
        Ok(Response::new(PublishManifestResponse {}))
    }
}
