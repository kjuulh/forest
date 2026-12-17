use anyhow::Context;
use forest_domain::{approvers::of_stages, org_presets::rules::RESOURCE_RELEASE_PIPELINE};
use forest_grpc_interface::{UpdateReleasePipelineRequest, UpdateReleasePipelineResponse};
use forest_grpc_mapping::{
    error::{approver_status, legacy_internal_status},
    projects::{project_status, required_project},
    release_pipelines::{record_to_proto, stages_from_proto},
};
use tonic::{Request, Response, Status};

use super::UpdateReleasePipeline;

impl UpdateReleasePipeline {
    pub async fn grpc(
        &self,
        request: Request<UpdateReleasePipelineRequest>,
    ) -> Result<Response<UpdateReleasePipelineResponse>, Status> {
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

        let stages = if req.update_stages {
            Some(
                stages_from_proto(req.stages)
                    .context("invalid stages")
                    .map_err(legacy_internal_status)?,
            )
        } else {
            None
        };
        if let Some(stages) = &stages {
            self.approvers
                .require_known(&project.organisation, &of_stages(stages))
                .await
                .map_err(approver_status)?;
        }

        let record = self
            .handle(&project_id, &req.name, req.enabled, stages)
            .await
            .context("update release pipeline")
            .map_err(legacy_internal_status)?;

        self.rule_sets
            .detach(RESOURCE_RELEASE_PIPELINE, record.id)
            .await
            .map_err(legacy_internal_status)?;

        Ok(Response::new(UpdateReleasePipelineResponse {
            pipeline: Some(record_to_proto(record).map_err(legacy_internal_status)?),
        }))
    }
}
