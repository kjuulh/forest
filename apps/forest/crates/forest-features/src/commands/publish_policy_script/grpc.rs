use forest_grpc_interface::{PublishPolicyScriptRequest, PublishPolicyScriptResponse};
use forest_grpc_mapping::policy_scripts as wire;
use tonic::{Request, Response, Status};

use super::PublishPolicyScript;

impl PublishPolicyScript {
    pub async fn grpc(
        &self,
        request: Request<PublishPolicyScriptRequest>,
    ) -> Result<Response<PublishPolicyScriptResponse>, Status> {
        let actor = self.auth.actor(request.extensions())?;
        let req = request.into_inner();
        self.auth
            .require_policy_admin(&actor, &req.organisation)
            .await?;

        let by = self.actors.label(&actor).await;
        let published = self
            .handle(&req.organisation, &req.name, &req.script, &by)
            .await
            .map_err(wire::to_status)?;

        Ok(Response::new(PublishPolicyScriptResponse {
            version: published.version,
            hash: published.hash,
            published: published.published,
        }))
    }
}
