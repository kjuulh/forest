mod grpc;

use forest_domain::release_pipelines::PipelineStages;
use forest_infrastructure::{ports::org_rule_sets::OrgRuleSets, runtime::authorize::Authorizer};
use forest_persistence::repositories::{
    approvers::Approvers,
    projects::Projects,
    release_pipelines::{PipelineRecord, ReleasePipelines, UpdatePipelineParams},
};
use uuid::Uuid;

#[derive(Clone)]
pub struct UpdateReleasePipeline {
    projects: Projects,
    pipelines: ReleasePipelines,
    approvers: Approvers,
    rule_sets: OrgRuleSets,
    auth: Authorizer,
}

impl UpdateReleasePipeline {
    pub fn new(
        projects: Projects,
        pipelines: ReleasePipelines,
        approvers: Approvers,
        rule_sets: OrgRuleSets,
        auth: Authorizer,
    ) -> Self {
        Self {
            projects,
            pipelines,
            approvers,
            rule_sets,
            auth,
        }
    }

    pub async fn handle(
        &self,
        project_id: &Uuid,
        name: &str,
        enabled: Option<bool>,
        stages: Option<PipelineStages>,
    ) -> anyhow::Result<PipelineRecord> {
        self.pipelines
            .update(project_id, name, UpdatePipelineParams { enabled, stages })
            .await
    }
}
