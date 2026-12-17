mod grpc;

use base64::Engine;
use forest_domain::organisation_domains::{AllowedDomainPolicy, normalize_domain};
use forest_infrastructure::runtime::authorize::Authorizer;
use forest_persistence::repositories::organisation_directory::{
    AllowedDomainRow, AllowedDomainServiceError, OrganisationDirectory,
};
use uuid::Uuid;

#[derive(Clone)]
pub struct AddAllowedDomain {
    directory: OrganisationDirectory,
    auth: Authorizer,
}

impl AddAllowedDomain {
    pub fn new(directory: OrganisationDirectory, auth: Authorizer) -> Self {
        Self { directory, auth }
    }

    pub async fn handle(
        &self,
        organisation_id: Uuid,
        domain: &str,
        policy: AllowedDomainPolicy,
        user_id: Uuid,
    ) -> Result<AllowedDomainRow, AllowedDomainServiceError> {
        if policy == AllowedDomainPolicy::AutoJoinOauth {
            return Err(AllowedDomainServiceError::PolicyNotYetSupported);
        }
        self.directory
            .require_admin(organisation_id, user_id)
            .await?;
        let domain = normalize_domain(domain)?;
        let mut bytes = [0u8; 32];
        rand::fill(&mut bytes[..]);
        let token = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(bytes);
        let row = self
            .directory
            .add_allowed_domain(organisation_id, &domain, policy.as_str(), &token, user_id)
            .await?;
        tracing::info!(target: "forest_server::services::organisations", %organisation_id, %domain, policy = policy.as_str(), created_by = %user_id, "org_allowed_domain.added");
        Ok(row)
    }
}
