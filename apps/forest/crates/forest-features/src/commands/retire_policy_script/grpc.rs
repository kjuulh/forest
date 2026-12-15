use forest_grpc_interface::{RetirePolicyScriptRequest, RetirePolicyScriptResponse};
use forest_grpc_mapping::policy_scripts as wire;
use tonic::{Request, Response, Status};

use super::RetirePolicyScript;

impl RetirePolicyScript {
    pub async fn grpc(
        &self,
        request: Request<RetirePolicyScriptRequest>,
    ) -> Result<Response<RetirePolicyScriptResponse>, Status> {
        let actor = self.auth.actor(request.extensions())?;
        let req = request.into_inner();
        self.auth
            .require_policy_admin(&actor, &req.organisation)
            .await?;

        let by = self.actors.label(&actor).await;
        let retired = self
            .handle(&req.organisation, &req.name, &by)
            .await
            .map_err(wire::to_status)?;

        Ok(Response::new(RetirePolicyScriptResponse {
            policy_script: Some(wire::to_proto(retired)),
        }))
    }
}
