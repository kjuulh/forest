use forest_grpc_interface::{GetPolicyScriptRequest, GetPolicyScriptResponse};
use forest_grpc_mapping::policy_scripts as wire;
use tonic::{Request, Response, Status};

use super::GetPolicyScript;

impl GetPolicyScript {
    pub async fn grpc(
        &self,
        request: Request<GetPolicyScriptRequest>,
    ) -> Result<Response<GetPolicyScriptResponse>, Status> {
        let actor = self.auth.actor(request.extensions())?;
        let req = request.into_inner();
        self.auth
            .require_org_member(&actor, &req.organisation)
            .await?;

        let (script, version) = self
            .handle(&req.organisation, &req.name, req.version)
            .await
            .map_err(wire::to_status)?;

        Ok(Response::new(wire::get_response(script, version)))
    }
}
