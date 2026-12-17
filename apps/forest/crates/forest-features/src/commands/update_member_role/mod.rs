mod grpc;

use forest_domain::organisation_members::validate_role;
use forest_infrastructure::runtime::authorize::UserClaimsAuthorizer;
use forest_persistence::repositories::organisation_directory::{
    MembershipError, OrganisationDirectory, OrganisationMemberWithUsernameRow,
};
use uuid::Uuid;

#[derive(Clone)]
pub struct UpdateMemberRole {
    directory: OrganisationDirectory,
    auth: UserClaimsAuthorizer,
}

impl UpdateMemberRole {
    pub fn new(directory: OrganisationDirectory, auth: UserClaimsAuthorizer) -> Self {
        Self { directory, auth }
    }

    pub async fn handle(
        &self,
        organisation_id: Uuid,
        user_id: Uuid,
        role: &str,
        requester_id: Uuid,
    ) -> anyhow::Result<OrganisationMemberWithUsernameRow> {
        validate_role(role)?;
        self.directory
            .require_admin(organisation_id, requester_id)
            .await
            .map_err(MembershipError::into_legacy)?;
        self.directory
            .update_member_role(organisation_id, user_id, role)
            .await
    }
}
