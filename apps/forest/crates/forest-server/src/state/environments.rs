use forest_features::{
    commands::{
        create_environment::CreateEnvironment, delete_environment::DeleteEnvironment,
        update_environment::UpdateEnvironment,
    },
    queries::{get_environment::GetEnvironment, list_environments::ListEnvironments},
};
use forest_infrastructure::{ports::org_events::OrgEvents, runtime::authorize::Authorizer};
use forest_persistence::repositories::environments::{Environments, PgEnvironments};

use super::{EventBusOrgEvents, State};
use crate::{grpc::authorize::ServerAuthorizer, services::event_bus::EventBusState};

pub struct EnvironmentFeatures {
    pub create: CreateEnvironment,
    pub get: GetEnvironment,
    pub list: ListEnvironments,
    pub update: UpdateEnvironment,
    pub delete: DeleteEnvironment,
}

pub trait EnvironmentFeaturesState {
    fn environment_features(&self) -> EnvironmentFeatures;
}

impl EnvironmentFeaturesState for State {
    fn environment_features(&self) -> EnvironmentFeatures {
        let environments = Environments::new(PgEnvironments::new(self.db.clone()));
        let auth = Authorizer::new(ServerAuthorizer::new(self.db.clone()));
        let events = OrgEvents::new(EventBusOrgEvents(self.event_bus()));
        EnvironmentFeatures {
            create: CreateEnvironment::new(environments.clone(), events.clone(), auth.clone()),
            get: GetEnvironment::new(environments.clone(), auth.clone()),
            list: ListEnvironments::new(environments.clone(), auth.clone()),
            update: UpdateEnvironment::new(environments.clone(), events.clone(), auth.clone()),
            delete: DeleteEnvironment::new(environments, events, auth),
        }
    }
}
