mod catalogue;
mod domains;
mod error;
mod join_offers;
mod members;
mod postgres;
mod records;
mod visibility;

pub use error::*;
pub use postgres::PgOrganisationDirectory;
pub use records::*;

use async_trait::async_trait;
use std::sync::Arc;
use uuid::Uuid;

#[async_trait]
pub trait OrganisationDirectoryRepository: Send + Sync {
    async fn create(&self, name: &str, creator_id: Uuid) -> anyhow::Result<Uuid>;
    async fn get_by_id(&self, id: Uuid) -> anyhow::Result<Option<OrganisationRow>>;
    async fn get_by_name(&self, name: &str) -> anyhow::Result<Option<OrganisationRow>>;
    async fn search(
        &self,
        query: &str,
        limit: i64,
        offset: i64,
    ) -> anyhow::Result<Page<OrganisationRow>>;
    async fn list_for_user(
        &self,
        user_id: Uuid,
        role: Option<&str>,
    ) -> anyhow::Result<Vec<OrganisationWithRoleRow>>;
    async fn require_admin(
        &self,
        organisation_id: Uuid,
        user_id: Uuid,
    ) -> Result<(), MembershipError>;
    async fn add_member(
        &self,
        organisation_id: Uuid,
        user_id: Uuid,
        role: &str,
    ) -> anyhow::Result<OrganisationMemberWithUsernameRow>;
    async fn remove_member(&self, organisation_id: Uuid, user_id: Uuid) -> anyhow::Result<()>;
    async fn update_member_role(
        &self,
        organisation_id: Uuid,
        user_id: Uuid,
        role: &str,
    ) -> anyhow::Result<OrganisationMemberWithUsernameRow>;
    async fn list_members(
        &self,
        organisation_id: Uuid,
        limit: i64,
        offset: i64,
    ) -> anyhow::Result<Page<OrganisationMemberWithUsernameRow>>;
    async fn set_visibility(&self, organisation: &str, visibility: &str)
    -> Result<(), sqlx::Error>;
    async fn get_visibility(
        &self,
        organisation: &str,
        project: Option<&str>,
    ) -> Result<VisibilityRecord, VisibilityReadError>;
    async fn add_allowed_domain(
        &self,
        organisation_id: Uuid,
        domain: &str,
        policy: &str,
        token: &str,
        created_by: Uuid,
    ) -> Result<AllowedDomainRow, AllowedDomainServiceError>;
    async fn remove_allowed_domain(
        &self,
        organisation_id: Uuid,
        domain: &str,
    ) -> Result<bool, AllowedDomainServiceError>;
    async fn list_allowed_domains(
        &self,
        organisation_id: Uuid,
    ) -> anyhow::Result<Vec<AllowedDomainRow>>;
    async fn get_allowed_domain(
        &self,
        organisation_id: Uuid,
        domain: &str,
    ) -> anyhow::Result<Option<AllowedDomainRow>>;
    async fn mark_dns_verified(&self, organisation_id: Uuid, domain: &str) -> anyhow::Result<()>;
    async fn list_join_offers(&self, user_id: Uuid) -> anyhow::Result<Vec<JoinOfferRow>>;
    async fn accept_join_offer(
        &self,
        user_id: Uuid,
        organisation_id: Uuid,
    ) -> Result<AcceptedJoinOffer, AcceptJoinOfferError>;
}

#[derive(Clone)]
pub struct OrganisationDirectory(Arc<dyn OrganisationDirectoryRepository>);

impl OrganisationDirectory {
    pub fn new(repository: impl OrganisationDirectoryRepository + 'static) -> Self {
        Self(Arc::new(repository))
    }

    pub async fn create(&self, name: &str, creator_id: Uuid) -> anyhow::Result<Uuid> {
        self.0.create(name, creator_id).await
    }

    pub async fn get_by_id(&self, id: Uuid) -> anyhow::Result<Option<OrganisationRow>> {
        self.0.get_by_id(id).await
    }

    pub async fn get_by_name(&self, name: &str) -> anyhow::Result<Option<OrganisationRow>> {
        self.0.get_by_name(name).await
    }

    pub async fn search(
        &self,
        query: &str,
        limit: i64,
        offset: i64,
    ) -> anyhow::Result<Page<OrganisationRow>> {
        self.0.search(query, limit, offset).await
    }

    pub async fn list_for_user(
        &self,
        user_id: Uuid,
        role: Option<&str>,
    ) -> anyhow::Result<Vec<OrganisationWithRoleRow>> {
        self.0.list_for_user(user_id, role).await
    }

    pub async fn require_admin(
        &self,
        organisation_id: Uuid,
        user_id: Uuid,
    ) -> Result<(), MembershipError> {
        self.0.require_admin(organisation_id, user_id).await
    }

    pub async fn add_member(
        &self,
        organisation_id: Uuid,
        user_id: Uuid,
        role: &str,
    ) -> anyhow::Result<OrganisationMemberWithUsernameRow> {
        self.0.add_member(organisation_id, user_id, role).await
    }

    pub async fn remove_member(&self, organisation_id: Uuid, user_id: Uuid) -> anyhow::Result<()> {
        self.0.remove_member(organisation_id, user_id).await
    }

    pub async fn update_member_role(
        &self,
        organisation_id: Uuid,
        user_id: Uuid,
        role: &str,
    ) -> anyhow::Result<OrganisationMemberWithUsernameRow> {
        self.0
            .update_member_role(organisation_id, user_id, role)
            .await
    }

    pub async fn list_members(
        &self,
        organisation_id: Uuid,
        limit: i64,
        offset: i64,
    ) -> anyhow::Result<Page<OrganisationMemberWithUsernameRow>> {
        self.0.list_members(organisation_id, limit, offset).await
    }

    pub async fn set_visibility(
        &self,
        organisation: &str,
        visibility: &str,
    ) -> Result<(), sqlx::Error> {
        self.0.set_visibility(organisation, visibility).await
    }

    pub async fn get_visibility(
        &self,
        organisation: &str,
        project: Option<&str>,
    ) -> Result<VisibilityRecord, VisibilityReadError> {
        self.0.get_visibility(organisation, project).await
    }

    pub async fn add_allowed_domain(
        &self,
        organisation_id: Uuid,
        domain: &str,
        policy: &str,
        token: &str,
        created_by: Uuid,
    ) -> Result<AllowedDomainRow, AllowedDomainServiceError> {
        self.0
            .add_allowed_domain(organisation_id, domain, policy, token, created_by)
            .await
    }

    pub async fn remove_allowed_domain(
        &self,
        organisation_id: Uuid,
        domain: &str,
    ) -> Result<bool, AllowedDomainServiceError> {
        self.0.remove_allowed_domain(organisation_id, domain).await
    }

    pub async fn list_allowed_domains(
        &self,
        organisation_id: Uuid,
    ) -> anyhow::Result<Vec<AllowedDomainRow>> {
        self.0.list_allowed_domains(organisation_id).await
    }

    pub async fn get_allowed_domain(
        &self,
        organisation_id: Uuid,
        domain: &str,
    ) -> anyhow::Result<Option<AllowedDomainRow>> {
        self.0.get_allowed_domain(organisation_id, domain).await
    }

    pub async fn mark_dns_verified(
        &self,
        organisation_id: Uuid,
        domain: &str,
    ) -> anyhow::Result<()> {
        self.0.mark_dns_verified(organisation_id, domain).await
    }

    pub async fn list_join_offers(&self, user_id: Uuid) -> anyhow::Result<Vec<JoinOfferRow>> {
        self.0.list_join_offers(user_id).await
    }

    pub async fn accept_join_offer(
        &self,
        user_id: Uuid,
        organisation_id: Uuid,
    ) -> Result<AcceptedJoinOffer, AcceptJoinOfferError> {
        self.0.accept_join_offer(user_id, organisation_id).await
    }
}
