use forest_domain::triggers::RESOURCE_TYPE;
use forest_grpc_interface::{DeleteTriggerRequest, DeleteTriggerResponse};
use forest_grpc_mapping::triggers as wire;
use forest_infrastructure::ports::org_events::OrgEvent;
use tonic::{Request, Response, Status};

use super::DeleteTrigger;

impl DeleteTrigger {
    pub async fn grpc(
        &self,
        request: Request<DeleteTriggerRequest>,
    ) -> Result<Response<DeleteTriggerResponse>, Status> {
        let actor = self.auth.actor(request.extensions())?;
        let req = request.into_inner();
        let project = wire::required_project(req.project)?;
        self.auth
            .require_org_member(&actor, &project.organisation)
            .await?;

        self.handle(&project.organisation, &project.project, &req.name)
            .await
            .map_err(|e| wire::to_status(e, "delete trigger"))?;

        // The rule set that materialised this trigger may place another one now that it is gone.
        self.rule_sets
            .reconcile_project(&project.organisation, &project.project)
            .await
            .map_err(|e| wire::to_status(e, "reconcile org rule sets for project"))?;

        self.events
            .emit(OrgEvent {
                organisation: project.organisation,
                project: project.project,
                resource_type: RESOURCE_TYPE,
                action: "deleted",
                resource_id: req.name,
                metadata: Default::default(),
            })
            .await;

        Ok(Response::new(DeleteTriggerResponse {}))
    }
}
