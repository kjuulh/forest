use forest_features::{
    commands::{
        create_release_pipeline::CreateReleasePipeline,
        delete_release_pipeline::DeleteReleasePipeline,
        update_release_pipeline::UpdateReleasePipeline,
    },
    queries::list_release_pipelines::ListReleasePipelines,
};
use forest_infrastructure::runtime::authorize::Authorizer;
use forest_persistence::repositories::{
    approvers::Approvers,
    projects::{PgProjects, Projects},
    release_pipelines::{PgReleasePipelines, ReleasePipelines},
};

use super::{OrgRuleSetsState, State};
use crate::grpc::authorize::ServerAuthorizer;

#[derive(Clone)]
pub(crate) struct ReleasePipelineFeatures {
    pub create: CreateReleasePipeline,
    pub update: UpdateReleasePipeline,
    pub delete: DeleteReleasePipeline,
    pub list: ListReleasePipelines,
}

pub(crate) trait ReleasePipelineFeaturesState {
    fn release_pipeline_features(&self) -> ReleasePipelineFeatures;
}

/// The repository the release path reads to pick a pipeline. It shares the
/// store behind `ReleasePipelineFeatures`; the release path predates the
/// feature layer and only needs `for_release`.
pub(crate) trait ReleasePipelinesState {
    fn release_pipelines(&self) -> ReleasePipelines;
}

impl ReleasePipelinesState for State {
    fn release_pipelines(&self) -> ReleasePipelines {
        ReleasePipelines::new(PgReleasePipelines::new(self.db.clone()))
    }
}

impl ReleasePipelineFeaturesState for State {
    fn release_pipeline_features(&self) -> ReleasePipelineFeatures {
        let projects = Projects::new(PgProjects::new(self.db.clone()));
        let pipelines = ReleasePipelines::new(PgReleasePipelines::new(self.db.clone()));
        let approvers = Approvers::new(self.db.clone());
        let rules = self.org_rule_sets();
        let auth = Authorizer::new(ServerAuthorizer::new(self.db.clone()));
        ReleasePipelineFeatures {
            create: CreateReleasePipeline::new(
                projects.clone(),
                pipelines.clone(),
                approvers.clone(),
                auth.clone(),
            ),
            update: UpdateReleasePipeline::new(
                projects.clone(),
                pipelines.clone(),
                approvers,
                rules.clone(),
                auth.clone(),
            ),
            delete: DeleteReleasePipeline::new(
                projects.clone(),
                pipelines.clone(),
                rules,
                auth.clone(),
            ),
            list: ListReleasePipelines::new(projects, pipelines, auth),
        }
    }
}
