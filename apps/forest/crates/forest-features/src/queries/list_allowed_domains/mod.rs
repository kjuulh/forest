mod grpc;

use forest_infrastructure::runtime::authorize::Authorizer;
use forest_persistence::repositories::organisation_directory::{
    AllowedDomainRow, OrganisationDirectory,
};
use uuid::Uuid;

#[derive(Clone)]
pub struct ListAllowedDomains {
    directory: OrganisationDirectory,
    auth: Authorizer,
}

impl ListAllowedDomains {
    pub fn new(directory: OrganisationDirectory, auth: Authorizer) -> Self {
        Self { directory, auth }
    }

    pub async fn handle(&self, organisation_id: Uuid) -> anyhow::Result<Vec<AllowedDomainRow>> {
        self.directory.list_allowed_domains(organisation_id).await
    }
}
