mod grpc;

use forest_infrastructure::runtime::authorize::UserClaimsAuthorizer;
use forest_persistence::repositories::organisation_directory::{
    AcceptJoinOfferError, OrganisationDirectory, OrganisationMemberWithUsernameRow,
};
use uuid::Uuid;

#[derive(Clone)]
pub struct AcceptJoinOffer {
    directory: OrganisationDirectory,
    auth: UserClaimsAuthorizer,
}

impl AcceptJoinOffer {
    pub fn new(directory: OrganisationDirectory, auth: UserClaimsAuthorizer) -> Self {
        Self { directory, auth }
    }

    pub async fn handle(
        &self,
        user_id: Uuid,
        organisation_id: Uuid,
    ) -> Result<OrganisationMemberWithUsernameRow, AcceptJoinOfferError> {
        let accepted = self
            .directory
            .accept_join_offer(user_id, organisation_id)
            .await?;
        tracing::info!(target: "forest_server::services::organisations", %organisation_id, %user_id, domain = %accepted.matched_domain, "org_auto_invite.accepted");
        Ok(accepted.member)
    }
}
