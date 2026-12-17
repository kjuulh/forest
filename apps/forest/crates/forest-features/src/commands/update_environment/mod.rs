mod grpc;

use forest_infrastructure::ports::org_events::{OrgEvent, OrgEvents};
use forest_infrastructure::runtime::authorize::Authorizer;
use forest_persistence::repositories::environments::{
    EnvironmentRecord, Environments, EnvironmentsError,
};
use uuid::Uuid;

#[derive(Clone)]
pub struct UpdateEnvironment {
    environments: Environments,
    events: OrgEvents,
    auth: Authorizer,
}

impl UpdateEnvironment {
    pub fn new(environments: Environments, events: OrgEvents, auth: Authorizer) -> Self {
        Self {
            environments,
            events,
            auth,
        }
    }

    pub async fn handle(
        &self,
        id: &Uuid,
        description: Option<&str>,
        sort_order: Option<i32>,
    ) -> Result<EnvironmentRecord, EnvironmentsError> {
        let record = self
            .environments
            .update(id, description, sort_order)
            .await?;
        self.events
            .emit(OrgEvent {
                organisation: record.organisation.clone(),
                project: String::new(),
                resource_type: "environment",
                action: "updated",
                resource_id: id.to_string(),
                metadata: [("name".into(), record.name.clone())].into(),
            })
            .await;
        Ok(record)
    }
}
