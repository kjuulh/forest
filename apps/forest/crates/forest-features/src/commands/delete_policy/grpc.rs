use anyhow::Context;
use forest_domain::policies::aggregate::RESOURCE_TYPE;
use forest_grpc_interface::{DeletePolicyRequest, DeletePolicyResponse};
use forest_grpc_mapping::{
    error::legacy_internal_status,
    projects::{project_status, required_project},
};
use forest_infrastructure::ports::org_events::OrgEvent;
use tonic::{Request, Response, Status};

use super::DeletePolicy;

impl DeletePolicy {
    pub async fn grpc(
        &self,
        request: Request<DeletePolicyRequest>,
    ) -> Result<Response<DeletePolicyResponse>, Status> {
        let actor = self.auth.actor(request.extensions())?;
        let req = request.into_inner();
        let project = required_project(req.project)?;
        self.auth
            .require_org_member(&actor, &project.organisation)
            .await?;

        let project_id = self
            .projects
            .id(&project.organisation, &project.project)
            .await
            .map_err(project_status)?;

        self.handle(&project_id, &req.name)
            .await
            .context("delete policy")
            .map_err(legacy_internal_status)?;

        self.rule_sets
            .reconcile_project(&project.organisation, &project.project)
            .await
            .context("reconcile org rule sets for project")
            .map_err(legacy_internal_status)?;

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

        Ok(Response::new(DeletePolicyResponse {}))
    }
}
