use forest_domain::triggers::RESOURCE_TYPE;
use forest_grpc_interface::{UpdateTriggerRequest, UpdateTriggerResponse};
use forest_grpc_mapping::triggers as wire;
use forest_infrastructure::ports::org_events::OrgEvent;
use tonic::{Request, Response, Status};

use super::UpdateTrigger;

impl UpdateTrigger {
    pub async fn grpc(
        &self,
        request: Request<UpdateTriggerRequest>,
    ) -> Result<Response<UpdateTriggerResponse>, Status> {
        let actor = self.auth.actor(request.extensions())?;
        let req = request.into_inner();
        let project = wire::required_project(req.project)?;
        self.auth
            .require_org_member(&actor, &project.organisation)
            .await?;

        let rec = self
            .handle(
                &project.organisation,
                &project.project,
                &req.name,
                req.enabled,
                wire::maybe_patterns(
                    req.branch_pattern,
                    req.title_pattern,
                    req.author_pattern,
                    req.commit_message_pattern,
                    req.source_type_pattern,
                ),
                wire::maybe_targets(req.target_environments, req.target_destinations),
                req.force_release,
                req.use_pipeline,
            )
            .await
            .map_err(|e| wire::to_status(e, "update trigger"))?;

        // A person's edit takes the trigger out of the rule set that materialised it, so a later
        // reconciliation keeps what they chose.
        self.rule_sets
            .detach(RESOURCE_TYPE, rec.id)
            .await
            .map_err(|e| wire::to_status(e, "detach trigger from its rule set"))?;

        self.events
            .emit(OrgEvent {
                organisation: project.organisation,
                project: project.project,
                resource_type: RESOURCE_TYPE,
                action: "updated",
                resource_id: rec.id.to_string(),
                metadata: [("name".to_owned(), rec.name.clone())].into(),
            })
            .await;

        Ok(Response::new(UpdateTriggerResponse {
            trigger: Some(wire::to_proto(rec)),
        }))
    }
}
