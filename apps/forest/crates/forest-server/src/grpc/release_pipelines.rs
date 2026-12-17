use anyhow::Context;
use forest_domain::approvers::of_stages;
use forest_grpc_interface::{release_pipeline_service_server::ReleasePipelineService, *};
use forest_grpc_mapping::{
    error::approver_status,
    release_pipelines::{record_to_proto, stages_from_proto},
};
use forest_persistence::repositories::approvers::Approvers;
use tonic::Response;

use crate::{
    grpc::{artifacts::GrpcErrorExt, authorize},
    services::{
        release_pipeline::{
            CreatePipelineParams, ReleasePipelineRegistryState, UpdatePipelineParams,
        },
        release_registry::ReleaseRegistryState,
    },
    state::{OrgRuleSetsState, State},
};

pub struct ReleasePipelinesServer {
    pub state: State,
}

#[async_trait::async_trait]
impl ReleasePipelineService for ReleasePipelinesServer {
    async fn create_release_pipeline(
        &self,
        request: tonic::Request<CreateReleasePipelineRequest>,
    ) -> Result<Response<CreateReleasePipelineResponse>, tonic::Status> {
        let actor = authorize::extract_actor(&request)?;
        let req = request.into_inner();

        let project = req
            .project
            .context("project is required")
            .to_internal_error()?;

        authorize::require_project_access(
            &self.state.db,
            &actor,
            &project,
            authorize::OrgRole::Member,
        )
        .await?;

        let project_id = self
            .state
            .release_registry()
            .get_project_id(&project.organisation, &project.project)
            .await
            .context("resolve project")
            .to_internal_error()?;

        let stages = stages_from_proto(req.stages)
            .context("invalid stages")
            .to_internal_error()?;
        Approvers::new(self.state.db.clone())
            .require_known(&project.organisation, &of_stages(&stages))
            .await
            .map_err(approver_status)?;

        let rec = self
            .state
            .release_pipeline_registry()
            .create(CreatePipelineParams {
                project_id,
                name: req.name,
                stages,
            })
            .await
            .context("create release pipeline")
            .to_internal_error()?;

        Ok(Response::new(CreateReleasePipelineResponse {
            pipeline: Some(record_to_proto(rec).to_internal_error()?),
        }))
    }

    async fn update_release_pipeline(
        &self,
        request: tonic::Request<UpdateReleasePipelineRequest>,
    ) -> Result<Response<UpdateReleasePipelineResponse>, tonic::Status> {
        let actor = authorize::extract_actor(&request)?;
        let req = request.into_inner();

        let project = req
            .project
            .context("project is required")
            .to_internal_error()?;

        authorize::require_project_access(
            &self.state.db,
            &actor,
            &project,
            authorize::OrgRole::Member,
        )
        .await?;

        let project_id = self
            .state
            .release_registry()
            .get_project_id(&project.organisation, &project.project)
            .await
            .context("resolve project")
            .to_internal_error()?;

        let stages = if req.update_stages {
            Some(
                stages_from_proto(req.stages)
                    .context("invalid stages")
                    .to_internal_error()?,
            )
        } else {
            None
        };
        if let Some(stages) = &stages {
            Approvers::new(self.state.db.clone())
                .require_known(&project.organisation, &of_stages(stages))
                .await
                .map_err(approver_status)?;
        }

        let rec = self
            .state
            .release_pipeline_registry()
            .update(
                &project_id,
                &req.name,
                UpdatePipelineParams {
                    enabled: req.enabled,
                    stages,
                },
            )
            .await
            .context("update release pipeline")
            .to_internal_error()?;

        self.state
            .org_rule_sets()
            .detach(
                forest_domain::org_presets::rules::RESOURCE_RELEASE_PIPELINE,
                rec.id,
            )
            .await
            .to_internal_error()?;

        Ok(Response::new(UpdateReleasePipelineResponse {
            pipeline: Some(record_to_proto(rec).to_internal_error()?),
        }))
    }

    async fn delete_release_pipeline(
        &self,
        request: tonic::Request<DeleteReleasePipelineRequest>,
    ) -> Result<Response<DeleteReleasePipelineResponse>, tonic::Status> {
        let actor = authorize::extract_actor(&request)?;
        let req = request.into_inner();

        let project = req
            .project
            .context("project is required")
            .to_internal_error()?;

        authorize::require_project_access(
            &self.state.db,
            &actor,
            &project,
            authorize::OrgRole::Member,
        )
        .await?;

        let project_id = self
            .state
            .release_registry()
            .get_project_id(&project.organisation, &project.project)
            .await
            .context("resolve project")
            .to_internal_error()?;

        self.state
            .release_pipeline_registry()
            .delete(&project_id, &req.name)
            .await
            .context("delete release pipeline")
            .to_internal_error()?;

        self.state
            .org_rule_sets()
            .reconcile_project(&project.organisation, &project.project)
            .await
            .context("reconcile org rule sets for project")
            .to_internal_error()?;

        Ok(Response::new(DeleteReleasePipelineResponse {}))
    }

    async fn list_release_pipelines(
        &self,
        request: tonic::Request<ListReleasePipelinesRequest>,
    ) -> Result<Response<ListReleasePipelinesResponse>, tonic::Status> {
        let actor = authorize::extract_actor(&request)?;
        let req = request.into_inner();

        let project = req
            .project
            .context("project is required")
            .to_internal_error()?;

        authorize::require_project_access(
            &self.state.db,
            &actor,
            &project,
            authorize::OrgRole::Member,
        )
        .await?;

        let project_id = self
            .state
            .release_registry()
            .get_project_id(&project.organisation, &project.project)
            .await
            .context("resolve project")
            .to_internal_error()?;

        let recs = self
            .state
            .release_pipeline_registry()
            .list(&project_id)
            .await
            .context("list release pipelines")
            .to_internal_error()?;

        let pipelines = recs
            .into_iter()
            .map(record_to_proto)
            .collect::<anyhow::Result<Vec<_>>>()
            .to_internal_error()?;

        Ok(Response::new(ListReleasePipelinesResponse { pipelines }))
    }
}
