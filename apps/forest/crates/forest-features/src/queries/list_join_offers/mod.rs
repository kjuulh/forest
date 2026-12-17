mod grpc;

use forest_infrastructure::runtime::authorize::UserClaimsAuthorizer;
use forest_persistence::repositories::organisation_directory::{
    JoinOfferRow, OrganisationDirectory,
};
use uuid::Uuid;

#[derive(Clone)]
pub struct ListJoinOffers {
    directory: OrganisationDirectory,
    auth: UserClaimsAuthorizer,
}

impl ListJoinOffers {
    pub fn new(directory: OrganisationDirectory, auth: UserClaimsAuthorizer) -> Self {
        Self { directory, auth }
    }

    pub async fn handle(&self, user_id: Uuid) -> anyhow::Result<Vec<JoinOfferRow>> {
        self.directory.list_join_offers(user_id).await
    }
}
