use async_trait::async_trait;
use sqlx::PgPool;
use uuid::Uuid;

use super::*;
use crate::repositories::error::DbError;

pub struct PgOrganisationDirectory(PgPool);

impl PgOrganisationDirectory {
    pub fn new(pool: PgPool) -> Self {
        Self(pool)
    }
}

#[async_trait]
impl OrganisationDirectoryRepository for PgOrganisationDirectory {
    async fn create(&self, name: &str, creator_id: Uuid) -> anyhow::Result<Uuid> {
        let organisation = catalogue::create_organisation(&self.0, Uuid::now_v7(), name).await?;
        members::add_member(&self.0, organisation.id, creator_id, "admin").await?;
        Ok(organisation.id)
    }

    async fn get_by_id(&self, id: Uuid) -> anyhow::Result<Option<OrganisationRow>> {
        catalogue::get_organisation(&self.0, id).await
    }

    async fn get_by_name(&self, name: &str) -> anyhow::Result<Option<OrganisationRow>> {
        catalogue::get_organisation_by_name(&self.0, name).await
    }

    async fn search(
        &self,
        query: &str,
        limit: i64,
        offset: i64,
    ) -> anyhow::Result<Page<OrganisationRow>> {
        let rows = catalogue::search_organisations(&self.0, query, limit, offset).await?;
        let total_count = catalogue::count_organisations_search(&self.0, query).await?;
        Ok(Page { rows, total_count })
    }

    async fn list_for_user(
        &self,
        user_id: Uuid,
        role: Option<&str>,
    ) -> anyhow::Result<Vec<OrganisationWithRoleRow>> {
        catalogue::list_organisations_by_user(&self.0, user_id, role).await
    }

    async fn require_admin(
        &self,
        organisation_id: Uuid,
        user_id: Uuid,
    ) -> Result<(), MembershipError> {
        let member = members::get_member(&self.0, organisation_id, user_id)
            .await
            .map_err(MembershipError::Db)?
            .ok_or(MembershipError::NotMember)?;
        if member.role != "admin" {
            return Err(MembershipError::NotAdmin);
        }
        Ok(())
    }

    async fn add_member(
        &self,
        organisation_id: Uuid,
        user_id: Uuid,
        role: &str,
    ) -> anyhow::Result<OrganisationMemberWithUsernameRow> {
        members::add_member(&self.0, organisation_id, user_id, role).await?;
        members::get_member_with_username(&self.0, organisation_id, user_id)
            .await?
            .ok_or_else(|| anyhow::anyhow!("member not found after insert"))
    }

    async fn remove_member(&self, organisation_id: Uuid, user_id: Uuid) -> anyhow::Result<()> {
        members::remove_member(&self.0, organisation_id, user_id).await?;
        Ok(())
    }

    async fn update_member_role(
        &self,
        organisation_id: Uuid,
        user_id: Uuid,
        role: &str,
    ) -> anyhow::Result<OrganisationMemberWithUsernameRow> {
        members::update_member_role(&self.0, organisation_id, user_id, role).await?;
        members::get_member_with_username(&self.0, organisation_id, user_id)
            .await?
            .ok_or_else(|| anyhow::anyhow!("member not found after update"))
    }

    async fn list_members(
        &self,
        organisation_id: Uuid,
        limit: i64,
        offset: i64,
    ) -> anyhow::Result<Page<OrganisationMemberWithUsernameRow>> {
        let rows = members::list_members(&self.0, organisation_id, limit, offset).await?;
        let total_count = members::count_members(&self.0, organisation_id).await?;
        Ok(Page { rows, total_count })
    }

    async fn set_visibility(
        &self,
        organisation: &str,
        visibility: &str,
    ) -> Result<(), sqlx::Error> {
        visibility::set(&self.0, organisation, visibility).await
    }

    async fn get_visibility(
        &self,
        organisation: &str,
        project: Option<&str>,
    ) -> Result<VisibilityRecord, VisibilityReadError> {
        visibility::get(&self.0, organisation, project).await
    }

    async fn add_allowed_domain(
        &self,
        organisation_id: Uuid,
        domain: &str,
        policy: &str,
        token: &str,
        created_by: Uuid,
    ) -> Result<AllowedDomainRow, AllowedDomainServiceError> {
        domains::add_allowed_domain(&self.0, organisation_id, domain, policy, token, created_by)
            .await
            .map_err(|e| match e {
                DbError::AlreadyExists(_) => AllowedDomainServiceError::AlreadyExists,
                other => AllowedDomainServiceError::other(other),
            })
    }

    async fn remove_allowed_domain(
        &self,
        organisation_id: Uuid,
        domain: &str,
    ) -> Result<bool, AllowedDomainServiceError> {
        domains::remove_allowed_domain(&self.0, organisation_id, domain)
            .await
            .map_err(AllowedDomainServiceError::other)
    }

    async fn list_allowed_domains(
        &self,
        organisation_id: Uuid,
    ) -> anyhow::Result<Vec<AllowedDomainRow>> {
        domains::list_allowed_domains(&self.0, organisation_id).await
    }

    async fn get_allowed_domain(
        &self,
        organisation_id: Uuid,
        domain: &str,
    ) -> anyhow::Result<Option<AllowedDomainRow>> {
        domains::get_allowed_domain(&self.0, organisation_id, domain).await
    }

    async fn mark_dns_verified(&self, organisation_id: Uuid, domain: &str) -> anyhow::Result<()> {
        domains::mark_dns_verified(&self.0, organisation_id, domain).await?;
        Ok(())
    }

    async fn list_join_offers(&self, user_id: Uuid) -> anyhow::Result<Vec<JoinOfferRow>> {
        join_offers::list_join_offers(&self.0, user_id).await
    }

    async fn accept_join_offer(
        &self,
        user_id: Uuid,
        organisation_id: Uuid,
    ) -> Result<AcceptedJoinOffer, AcceptJoinOfferError> {
        join_offers::accept(&self.0, user_id, organisation_id).await
    }
}
