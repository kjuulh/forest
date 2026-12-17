mod grpc;

use forest_infrastructure::runtime::authorize::Authorizer;
use forest_persistence::repositories::{
    projects::Projects,
    release_pipelines::{PipelineRecord, ReleasePipelines},
};
use uuid::Uuid;

#[derive(Clone)]
pub struct ListReleasePipelines {
    projects: Projects,
    pipelines: ReleasePipelines,
    auth: Authorizer,
}

impl ListReleasePipelines {
    pub fn new(projects: Projects, pipelines: ReleasePipelines, auth: Authorizer) -> Self {
        Self {
            projects,
            pipelines,
            auth,
        }
    }

    pub async fn handle(&self, project_id: &Uuid) -> anyhow::Result<Vec<PipelineRecord>> {
        self.pipelines.list(project_id).await
    }
}
