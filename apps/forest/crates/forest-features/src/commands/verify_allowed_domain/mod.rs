mod grpc;

use forest_domain::organisation_domains::normalize_domain;
use forest_infrastructure::ports::dns::Dns;
use forest_infrastructure::runtime::authorize::Authorizer;
use forest_persistence::repositories::organisation_directory::{
    OrganisationDirectory, VerifyAllowedDomainError, VerifyAllowedDomainOutcome,
};
use uuid::Uuid;

#[derive(Clone)]
pub struct VerifyAllowedDomain {
    directory: OrganisationDirectory,
    auth: Authorizer,
    dns: Dns,
}

impl VerifyAllowedDomain {
    pub fn new(directory: OrganisationDirectory, auth: Authorizer, dns: Dns) -> Self {
        Self {
            directory,
            auth,
            dns,
        }
    }

    pub async fn handle(
        &self,
        organisation_id: Uuid,
        domain: &str,
        user_id: Uuid,
    ) -> Result<VerifyAllowedDomainOutcome, VerifyAllowedDomainError> {
        use VerifyAllowedDomainError as Error;
        use VerifyAllowedDomainOutcome as Outcome;

        self.directory
            .require_admin(organisation_id, user_id)
            .await
            .map_err(Error::from_membership)?;
        let domain = normalize_domain(domain).map_err(Error::Invalid)?;
        let row = self
            .directory
            .get_allowed_domain(organisation_id, &domain)
            .await
            .map_err(Error::Other)?
            .ok_or(Error::NotFound)?;
        if row.dns_verified_at.is_some() {
            return Ok(Outcome::AlreadyVerified);
        }
        let records = self
            .dns
            .lookup_txt(&format!("_forest-verify.{domain}"))
            .await
            .map_err(Error::DnsLookup)?;
        if !records
            .iter()
            .any(|r| r.trim() == row.dns_verification_token)
        {
            tracing::info!(target: "forest_server::services::organisations", %organisation_id, %domain, records_found = records.len(), "org_allowed_domain.verify_missing_txt");
            return Ok(Outcome::Missing);
        }
        self.directory
            .mark_dns_verified(organisation_id, &domain)
            .await
            .map_err(Error::Other)?;
        tracing::info!(target: "forest_server::services::organisations", %organisation_id, %domain, verified_by = %user_id, "org_allowed_domain.verified");
        Ok(Outcome::Verified)
    }
}
