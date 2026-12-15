use forest_grpc_interface::{ListTriggersRequest, ListTriggersResponse};
use forest_grpc_mapping::triggers as wire;
use tonic::{Request, Response, Status};

use super::ListTriggers;

impl ListTriggers {
    pub async fn grpc(
        &self,
        request: Request<ListTriggersRequest>,
    ) -> Result<Response<ListTriggersResponse>, Status> {
        let actor = self.auth.actor(request.extensions())?;
        let req = request.into_inner();
        let project = wire::required_project(req.project)?;
        self.auth
            .require_org_member(&actor, &project.organisation)
            .await?;

        let triggers = self
            .handle(&project.organisation, &project.project)
            .await
            .map_err(|e| wire::to_status(e, "list triggers"))?;

        Ok(Response::new(ListTriggersResponse {
            triggers: triggers.into_iter().map(wire::to_proto).collect(),
        }))
    }
}
