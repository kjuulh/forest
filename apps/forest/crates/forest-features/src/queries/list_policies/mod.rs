mod grpc;

use forest_infrastructure::runtime::authorize::Authorizer;
use forest_persistence::repositories::{
    policies::{Policies, PolicyRecord},
    projects::Projects,
};
use uuid::Uuid;

#[derive(Clone)]
pub struct ListPolicies {
    projects: Projects,
    policies: Policies,
    auth: Authorizer,
}

impl ListPolicies {
    pub fn new(projects: Projects, policies: Policies, auth: Authorizer) -> Self {
        Self {
            projects,
            policies,
            auth,
        }
    }

    pub async fn handle(&self, project_id: &Uuid) -> anyhow::Result<Vec<PolicyRecord>> {
        self.policies.list(project_id).await
    }
}
