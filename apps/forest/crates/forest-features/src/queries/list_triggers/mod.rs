mod grpc;

use forest_infrastructure::runtime::authorize::Authorizer;
use forest_persistence::repositories::{
    projects::Projects,
    triggers::{TriggerRecord, Triggers, TriggersError},
};
use uuid::Uuid;

#[derive(Clone)]
pub struct ListTriggers {
    projects: Projects,
    triggers: Triggers,
    auth: Authorizer,
}

impl ListTriggers {
    pub fn new(projects: Projects, triggers: Triggers, auth: Authorizer) -> Self {
        Self {
            projects,
            triggers,
            auth,
        }
    }

    /// The RPC entry: the project named by the request, resolved before anything is read.
    pub async fn handle(
        &self,
        organisation: &str,
        project: &str,
    ) -> Result<Vec<TriggerRecord>, TriggersError> {
        let project_id = self.projects.id(organisation, project).await?;
        self.handle_in_project(project_id).await
    }

    /// The entry a caller that already holds the project id uses.
    pub async fn handle_in_project(
        &self,
        project_id: Uuid,
    ) -> Result<Vec<TriggerRecord>, TriggersError> {
        Ok(self.triggers.list(&project_id).await?)
    }
}
