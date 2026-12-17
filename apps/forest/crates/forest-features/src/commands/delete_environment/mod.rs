mod grpc;

use forest_infrastructure::ports::org_events::{OrgEvent, OrgEvents};
use forest_infrastructure::runtime::authorize::Authorizer;
use forest_persistence::repositories::environments::{Environments, EnvironmentsError};
use uuid::Uuid;

#[derive(Clone)]
pub struct DeleteEnvironment {
    environments: Environments,
    events: OrgEvents,
    auth: Authorizer,
}

impl DeleteEnvironment {
    pub fn new(environments: Environments, events: OrgEvents, auth: Authorizer) -> Self {
        Self {
            environments,
            events,
            auth,
        }
    }

    pub async fn handle(&self, id: &Uuid) -> Result<(), EnvironmentsError> {
        self.environments.delete(id).await?;
        self.events
            .emit(OrgEvent {
                organisation: String::new(),
                project: String::new(),
                resource_type: "environment",
                action: "deleted",
                resource_id: id.to_string(),
                metadata: Default::default(),
            })
            .await;
        Ok(())
    }
}
