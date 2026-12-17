mod grpc;

use forest_domain::release_pipelines::PipelineStages;
use forest_infrastructure::runtime::authorize::Authorizer;
use forest_persistence::repositories::{
    approvers::Approvers,
    projects::Projects,
    release_pipelines::{CreatePipelineParams, PipelineRecord, ReleasePipelines},
};
use uuid::Uuid;

#[derive(Clone)]
pub struct CreateReleasePipeline {
    projects: Projects,
    pipelines: ReleasePipelines,
    approvers: Approvers,
    auth: Authorizer,
}

impl CreateReleasePipeline {
    pub fn new(
        projects: Projects,
        pipelines: ReleasePipelines,
        approvers: Approvers,
        auth: Authorizer,
    ) -> Self {
        Self {
            projects,
            pipelines,
            approvers,
            auth,
        }
    }

    pub async fn handle(
        &self,
        project_id: Uuid,
        name: String,
        stages: PipelineStages,
    ) -> anyhow::Result<PipelineRecord> {
        self.pipelines
            .create(CreatePipelineParams {
                project_id,
                name,
                stages,
            })
            .await
    }
}
