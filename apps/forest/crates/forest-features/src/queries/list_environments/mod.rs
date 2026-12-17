mod grpc;

use forest_infrastructure::runtime::authorize::Authorizer;
use forest_persistence::repositories::environments::{
    EnvironmentRecord, Environments, EnvironmentsError,
};

#[derive(Clone)]
pub struct ListEnvironments {
    environments: Environments,
    auth: Authorizer,
}

impl ListEnvironments {
    pub fn new(environments: Environments, auth: Authorizer) -> Self {
        Self { environments, auth }
    }

    pub async fn handle(
        &self,
        organisation: &str,
    ) -> Result<Vec<EnvironmentRecord>, EnvironmentsError> {
        self.environments.list(organisation).await
    }
}
