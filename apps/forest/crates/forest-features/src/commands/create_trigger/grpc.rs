use forest_domain::triggers::RESOURCE_TYPE;
use forest_grpc_interface::{CreateTriggerRequest, CreateTriggerResponse};
use forest_grpc_mapping::triggers as wire;
use forest_infrastructure::ports::org_events::OrgEvent;
use tonic::{Request, Response, Status};

use super::CreateTrigger;

impl CreateTrigger {
    pub async fn grpc(
        &self,
        request: Request<CreateTriggerRequest>,
    ) -> Result<Response<CreateTriggerResponse>, Status> {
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
                req.name,
                wire::patterns(
                    req.branch_pattern,
                    req.title_pattern,
                    req.author_pattern,
                    req.commit_message_pattern,
                    req.source_type_pattern,
                ),
                wire::targets(req.target_environments, req.target_destinations),
                req.force_release,
                req.use_pipeline,
            )
            .await
            .map_err(|e| wire::to_status(e, "create trigger"))?;

        self.events
            .emit(OrgEvent {
                organisation: project.organisation,
                project: project.project,
                resource_type: RESOURCE_TYPE,
                action: "created",
                resource_id: rec.id.to_string(),
                metadata: [("name".to_owned(), rec.name.clone())].into(),
            })
            .await;

        Ok(Response::new(CreateTriggerResponse {
            trigger: Some(wire::to_proto(rec)),
        }))
    }
}
