mod grpc;

use forest_infrastructure::{ports::org_rule_sets::OrgRuleSets, runtime::authorize::Authorizer};
use forest_persistence::repositories::{projects::Projects, release_pipelines::ReleasePipelines};
use uuid::Uuid;

#[derive(Clone)]
pub struct DeleteReleasePipeline {
    projects: Projects,
    pipelines: ReleasePipelines,
    rule_sets: OrgRuleSets,
    auth: Authorizer,
}

impl DeleteReleasePipeline {
    pub fn new(
        projects: Projects,
        pipelines: ReleasePipelines,
        rule_sets: OrgRuleSets,
        auth: Authorizer,
    ) -> Self {
        Self {
            projects,
            pipelines,
            rule_sets,
            auth,
        }
    }

    pub async fn handle(&self, project_id: &Uuid, name: &str) -> anyhow::Result<()> {
        self.pipelines.delete(project_id, name).await
    }
}
