mod grpc;

use forest_infrastructure::ports::org_events::{OrgEvent, OrgEvents};
use forest_infrastructure::runtime::authorize::Authorizer;
use forest_persistence::repositories::environments::{
    EnvironmentRecord, Environments, EnvironmentsError,
};

#[derive(Clone)]
pub struct CreateEnvironment {
    environments: Environments,
    events: OrgEvents,
    auth: Authorizer,
}

impl CreateEnvironment {
    pub fn new(environments: Environments, events: OrgEvents, auth: Authorizer) -> Self {
        Self {
            environments,
            events,
            auth,
        }
    }

    pub async fn handle(
        &self,
        organisation: String,
        name: String,
        description: Option<&str>,
        sort_order: i32,
    ) -> Result<EnvironmentRecord, EnvironmentsError> {
        let record = self
            .environments
            .create(&organisation, &name, description, sort_order)
            .await?;
        self.events
            .emit(OrgEvent {
                organisation,
                project: String::new(),
                resource_type: "environment",
                action: "created",
                resource_id: record.id.to_string(),
                metadata: [("name".into(), name)].into(),
            })
            .await;
        Ok(record)
    }
}
