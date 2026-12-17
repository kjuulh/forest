mod grpc;

use forest_infrastructure::runtime::authorize::UserClaimsAuthorizer;
use forest_persistence::repositories::organisation_directory::OrganisationDirectory;
use uuid::Uuid;

#[derive(Clone)]
pub struct CreateOrganisation {
    directory: OrganisationDirectory,
    auth: UserClaimsAuthorizer,
}

impl CreateOrganisation {
    pub fn new(directory: OrganisationDirectory, auth: UserClaimsAuthorizer) -> Self {
        Self { directory, auth }
    }

    pub async fn handle(&self, name: &str, creator_id: Uuid) -> anyhow::Result<Uuid> {
        self.directory.create(name, creator_id).await
    }
}
