use anyhow::Context;
use forest_grpc_interface::{ListReleasePipelinesRequest, ListReleasePipelinesResponse};
use forest_grpc_mapping::{
    error::legacy_internal_status,
    projects::{project_status, required_project},
    release_pipelines::record_to_proto,
};
use tonic::{Request, Response, Status};

use super::ListReleasePipelines;

impl ListReleasePipelines {
    pub async fn grpc(
        &self,
        request: Request<ListReleasePipelinesRequest>,
    ) -> Result<Response<ListReleasePipelinesResponse>, Status> {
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

        let records = self
            .handle(&project_id)
            .await
            .context("list release pipelines")
            .map_err(legacy_internal_status)?;

        let pipelines = records
            .into_iter()
            .map(record_to_proto)
            .collect::<anyhow::Result<Vec<_>>>()
            .map_err(legacy_internal_status)?;

        Ok(Response::new(ListReleasePipelinesResponse { pipelines }))
    }
}
