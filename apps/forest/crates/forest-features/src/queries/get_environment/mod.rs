mod grpc;

use forest_infrastructure::runtime::authorize::Authorizer;
use forest_persistence::repositories::environments::{
    EnvironmentLookup, EnvironmentRecord, Environments, EnvironmentsError,
};

#[derive(Clone)]
pub struct GetEnvironment {
    environments: Environments,
    auth: Authorizer,
}

impl GetEnvironment {
    pub fn new(environments: Environments, auth: Authorizer) -> Self {
        Self { environments, auth }
    }

    async fn locate(
        &self,
        lookup: EnvironmentLookup,
    ) -> Result<Option<EnvironmentRecord>, EnvironmentsError> {
        match lookup {
            EnvironmentLookup::Id(id) => self.environments.get_by_id(&id).await,
            EnvironmentLookup::Name { organisation, name } => {
                self.environments
                    .get_by_org_name(&organisation, &name)
                    .await
            }
        }
    }

    pub fn handle(
        &self,
        record: Option<EnvironmentRecord>,
    ) -> Result<EnvironmentRecord, EnvironmentsError> {
        record.ok_or(EnvironmentsError::MissingOnGet)
    }
}
