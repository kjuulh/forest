use anyhow::Context;
use forest_grpc_interface::{DeleteReleasePipelineRequest, DeleteReleasePipelineResponse};
use forest_grpc_mapping::{
    error::legacy_internal_status,
    projects::{project_status, required_project},
};
use tonic::{Request, Response, Status};

use super::DeleteReleasePipeline;

impl DeleteReleasePipeline {
    pub async fn grpc(
        &self,
        request: Request<DeleteReleasePipelineRequest>,
    ) -> Result<Response<DeleteReleasePipelineResponse>, Status> {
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
            .context("delete release pipeline")
            .map_err(legacy_internal_status)?;

        self.rule_sets
            .reconcile_project(&project.organisation, &project.project)
            .await
            .context("reconcile org rule sets for project")
            .map_err(legacy_internal_status)?;

        Ok(Response::new(DeleteReleasePipelineResponse {}))
    }
}
