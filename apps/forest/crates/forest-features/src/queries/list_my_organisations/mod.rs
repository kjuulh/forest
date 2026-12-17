mod grpc;

use forest_infrastructure::runtime::authorize::UserClaimsAuthorizer;
use forest_persistence::repositories::organisation_directory::{
    OrganisationDirectory, OrganisationWithRoleRow,
};
use uuid::Uuid;

#[derive(Clone)]
pub struct ListMyOrganisations {
    directory: OrganisationDirectory,
    auth: UserClaimsAuthorizer,
}

impl ListMyOrganisations {
    pub fn new(directory: OrganisationDirectory, auth: UserClaimsAuthorizer) -> Self {
        Self { directory, auth }
    }

    pub async fn handle(
        &self,
        user_id: Uuid,
        role: Option<&str>,
    ) -> anyhow::Result<Vec<OrganisationWithRoleRow>> {
        self.directory.list_for_user(user_id, role).await
    }
}
