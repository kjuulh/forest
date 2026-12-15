use forest_grpc_interface::{ListPolicyScriptsRequest, ListPolicyScriptsResponse};
use forest_grpc_mapping::policy_scripts as wire;
use tonic::{Request, Response, Status};

use super::ListPolicyScripts;

impl ListPolicyScripts {
    pub async fn grpc(
        &self,
        request: Request<ListPolicyScriptsRequest>,
    ) -> Result<Response<ListPolicyScriptsResponse>, Status> {
        let actor = self.auth.actor(request.extensions())?;
        let req = request.into_inner();
        self.auth
            .require_org_member(&actor, &req.organisation)
            .await?;

        let scripts = self
            .handle(&req.organisation)
            .await
            .map_err(wire::to_status)?;

        Ok(Response::new(ListPolicyScriptsResponse {
            policy_scripts: scripts.into_iter().map(wire::to_proto).collect(),
        }))
    }
}
