mod grpc;

use forest_infrastructure::runtime::authorize::UserClaimsAuthorizer;
use forest_persistence::repositories::organisation_directory::{
    MembershipError, OrganisationDirectory,
};
use uuid::Uuid;

#[derive(Clone)]
pub struct RemoveMember {
    directory: OrganisationDirectory,
    auth: UserClaimsAuthorizer,
}

impl RemoveMember {
    pub fn new(directory: OrganisationDirectory, auth: UserClaimsAuthorizer) -> Self {
        Self { directory, auth }
    }

    pub async fn handle(
        &self,
        organisation_id: Uuid,
        user_id: Uuid,
        requester_id: Uuid,
    ) -> anyhow::Result<()> {
        self.directory
            .require_admin(organisation_id, requester_id)
            .await
            .map_err(MembershipError::into_legacy)?;
        self.directory.remove_member(organisation_id, user_id).await
    }
}
