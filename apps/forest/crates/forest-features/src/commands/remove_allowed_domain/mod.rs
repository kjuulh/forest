mod grpc;

use forest_domain::organisation_domains::normalize_domain;
use forest_infrastructure::runtime::authorize::Authorizer;
use forest_persistence::repositories::organisation_directory::{
    AllowedDomainServiceError, OrganisationDirectory,
};
use uuid::Uuid;

#[derive(Clone)]
pub struct RemoveAllowedDomain {
    directory: OrganisationDirectory,
    auth: Authorizer,
}

impl RemoveAllowedDomain {
    pub fn new(directory: OrganisationDirectory, auth: Authorizer) -> Self {
        Self { directory, auth }
    }

    pub async fn handle(
        &self,
        organisation_id: Uuid,
        domain: &str,
        user_id: Uuid,
    ) -> Result<bool, AllowedDomainServiceError> {
        self.directory
            .require_admin(organisation_id, user_id)
            .await?;
        let domain = normalize_domain(domain)?;
        let removed = self
            .directory
            .remove_allowed_domain(organisation_id, &domain)
            .await?;
        if removed {
            tracing::info!(target: "forest_server::services::organisations", %organisation_id, %domain, removed_by = %user_id, "org_allowed_domain.removed");
        }
        Ok(removed)
    }
}
