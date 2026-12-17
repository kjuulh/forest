mod grpc;

use forest_infrastructure::runtime::authorize::Authorizer;
use forest_persistence::repositories::organisation_directory::{
    OrganisationDirectory, OrganisationMemberWithUsernameRow, Page,
};
use uuid::Uuid;

#[derive(Clone)]
pub struct ListMembers {
    directory: OrganisationDirectory,
    auth: Authorizer,
}

impl ListMembers {
    pub fn new(directory: OrganisationDirectory, auth: Authorizer) -> Self {
        Self { directory, auth }
    }

    pub async fn handle(
        &self,
        organisation_id: Uuid,
        limit: i64,
        offset: i64,
    ) -> anyhow::Result<Page<OrganisationMemberWithUsernameRow>> {
        self.directory
            .list_members(organisation_id, limit, offset)
            .await
    }
}
