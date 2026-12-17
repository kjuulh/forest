use chrono::{DateTime, Utc};
use forest_domain::organisation_domains::AllowedDomainPolicy;
use forest_grpc_interface::{
    AllowedDomain, GetVisibilityResponse, JoinOffer, ListMembersResponse,
    ListMyOrganisationsResponse, Organisation, OrganisationMember, SearchOrganisationsResponse,
    VerifyAllowedDomainResponse, get_organisation_request::Identifier,
    verify_allowed_domain_response::Status as Verification,
};
use forest_persistence::repositories::organisation_directory::*;
use tonic::Status;
use uuid::Uuid;

pub fn to_status(err: anyhow::Error) -> Status {
    super::error::database_status(&err).unwrap_or_else(|| super::error::service_status(err))
}

pub fn allowed_domain_status(err: AllowedDomainServiceError) -> Status {
    use AllowedDomainServiceError::*;
    match err {
        Invalid(inner) => Status::invalid_argument(inner.to_string()),
        PolicyNotYetSupported => Status::unimplemented(err.to_string()),
        AlreadyExists => Status::already_exists(err.to_string()),
        NotMember | NotAdmin => Status::permission_denied(err.to_string()),
        Other(inner) => to_status(inner),
    }
}

pub fn verify_domain_status(err: VerifyAllowedDomainError) -> Status {
    use VerifyAllowedDomainError::*;
    match err {
        Invalid(inner) => Status::invalid_argument(inner.to_string()),
        NotMember | NotAdmin => Status::permission_denied(err.to_string()),
        NotFound => Status::not_found(err.to_string()),
        DnsLookup(_) => Status::unavailable(err.to_string()),
        Other(inner) => to_status(inner),
    }
}

pub fn accept_offer_status(err: AcceptJoinOfferError) -> Status {
    match err {
        AcceptJoinOfferError::NotEligible => Status::permission_denied(err.to_string()),
        AcceptJoinOfferError::Other(inner) => to_status(inner),
    }
}

pub fn set_visibility_status(err: impl std::fmt::Display) -> Status {
    tracing::error!(target: "forest_server::grpc::organisations", "set organisation visibility: {err}");
    Status::internal("failed to set organisation visibility")
}

pub fn get_visibility_status(err: VisibilityReadError) -> Status {
    match err {
        VisibilityReadError::Organisation(inner) => {
            tracing::error!(target: "forest_server::grpc::organisations", "get organisation visibility: {inner}");
            Status::internal("failed to read organisation visibility")
        }
        VisibilityReadError::Project(inner) => {
            tracing::error!(target: "forest_server::grpc::organisations", "get project visibility: {inner}");
            Status::internal("failed to read project visibility")
        }
        VisibilityReadError::ProjectNotFound => Status::not_found("project not found"),
    }
}

pub fn organisation_id(id: &str) -> Result<Uuid, Status> {
    id.parse()
        .map_err(|_| Status::invalid_argument("invalid organisation_id"))
}

pub fn user_id(id: &str) -> Result<Uuid, Status> {
    id.parse()
        .map_err(|_| Status::invalid_argument("invalid user_id"))
}

pub fn lookup(identifier: Option<Identifier>) -> Result<OrganisationLookup, Status> {
    match identifier {
        Some(Identifier::OrganisationId(id)) => Ok(OrganisationLookup::Id(organisation_id(&id)?)),
        Some(Identifier::Name(name)) => Ok(OrganisationLookup::Name(name)),
        None => Err(Status::invalid_argument("identifier is required")),
    }
}

pub fn required_organisation(row: Option<OrganisationRow>) -> Result<Organisation, Status> {
    row.map(organisation)
        .ok_or_else(|| Status::not_found("organisation not found"))
}

pub fn visibility(record: VisibilityRecord, can_change: bool) -> GetVisibilityResponse {
    GetVisibilityResponse {
        organisation_visibility: record.organisation,
        project_visibility: record.project,
        can_change,
    }
}

pub fn allowed_domain_policy(policy: &str) -> Result<AllowedDomainPolicy, Status> {
    if policy.is_empty() {
        Ok(AllowedDomainPolicy::AutoInviteAnyVerified)
    } else {
        AllowedDomainPolicy::parse(policy).map_err(|e| Status::invalid_argument(e.to_string()))
    }
}

fn timestamp(t: DateTime<Utc>) -> prost_types::Timestamp {
    prost_types::Timestamp {
        seconds: t.timestamp(),
        nanos: t.timestamp_subsec_nanos() as i32,
    }
}

fn organisation(row: OrganisationRow) -> Organisation {
    Organisation {
        organisation_id: row.id.to_string(),
        name: row.name,
        created_at: Some(timestamp(row.created_at)),
    }
}

pub fn list_my_organisations(rows: Vec<OrganisationWithRoleRow>) -> ListMyOrganisationsResponse {
    let (organisations, roles) = rows
        .into_iter()
        .map(|row| {
            (
                Organisation {
                    organisation_id: row.id.to_string(),
                    name: row.name,
                    created_at: Some(timestamp(row.created_at)),
                },
                row.role,
            )
        })
        .unzip();
    ListMyOrganisationsResponse {
        organisations,
        roles,
    }
}

pub fn member(row: OrganisationMemberWithUsernameRow) -> OrganisationMember {
    OrganisationMember {
        user_id: row.user_id.to_string(),
        username: row.username,
        role: row.role,
        joined_at: Some(timestamp(row.created_at)),
    }
}

pub fn allowed_domain(row: AllowedDomainRow) -> AllowedDomain {
    let policy = AllowedDomainPolicy::parse(&row.policy).unwrap_or(AllowedDomainPolicy::ManualOnly);
    AllowedDomain {
        domain: row.domain,
        policy: policy.as_str().to_string(),
        dns_verification_token: row.dns_verification_token,
        dns_verified_at: row.dns_verified_at.map(timestamp),
        created_at: Some(timestamp(row.created_at)),
        created_by_user_id: row.created_by.to_string(),
    }
}

pub fn verification(outcome: VerifyAllowedDomainOutcome) -> VerifyAllowedDomainResponse {
    use VerifyAllowedDomainOutcome::*;
    let status = match outcome {
        Verified => Verification::Verified,
        AlreadyVerified => Verification::AlreadyVerified,
        Missing => Verification::Missing,
    };
    VerifyAllowedDomainResponse {
        status: status as i32,
    }
}

pub fn join_offer(row: JoinOfferRow) -> JoinOffer {
    JoinOffer {
        organisation_id: row.organisation_id.to_string(),
        organisation_name: row.organisation_name,
        matched_domain: row.matched_domain,
    }
}

pub struct Pagination {
    pub limit: i64,
    pub offset: i64,
}

impl Pagination {
    pub fn new(page_size: i32, page_token: &str) -> Self {
        Self {
            limit: if page_size > 0 {
                i64::from(page_size)
            } else {
                50
            },
            offset: page_token.parse().unwrap_or(0),
        }
    }

    fn next_token(&self, total_count: i64) -> String {
        let next_offset = self.offset + self.limit;
        if next_offset < total_count {
            next_offset.to_string()
        } else {
            String::new()
        }
    }

    pub fn organisations(self, result: Page<OrganisationRow>) -> SearchOrganisationsResponse {
        SearchOrganisationsResponse {
            organisations: result.rows.into_iter().map(organisation).collect(),
            next_page_token: self.next_token(result.total_count),
            total_count: result.total_count as i32,
        }
    }

    pub fn members(self, result: Page<OrganisationMemberWithUsernameRow>) -> ListMembersResponse {
        ListMembersResponse {
            members: result.rows.into_iter().map(member).collect(),
            next_page_token: self.next_token(result.total_count),
            total_count: result.total_count as i32,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use forest_persistence::repositories::error::DbError;
    use tonic::Code;

    #[test]
    fn legacy_membership_and_domain_membership_refusals_have_different_codes() {
        let legacy = to_status(MembershipError::NotAdmin.into_legacy());
        let domain = allowed_domain_status(AllowedDomainServiceError::NotAdmin);
        let verify = verify_domain_status(VerifyAllowedDomainError::NotAdmin);
        assert_eq!(
            (legacy.code(), legacy.message()),
            (Code::Internal, "internal error")
        );
        assert_eq!(
            (domain.code(), domain.message()),
            (
                Code::PermissionDenied,
                "only admins can perform this action"
            )
        );
        assert_eq!(
            (verify.code(), verify.message()),
            (Code::PermissionDenied, "only admins can verify domains")
        );
    }

    #[test]
    fn domain_refusals_distinguish_unsupported_policy_missing_domain_and_ineligible_join() {
        let policy = allowed_domain_status(AllowedDomainServiceError::PolicyNotYetSupported);
        let verify = verify_domain_status(VerifyAllowedDomainError::NotFound);
        let join = accept_offer_status(AcceptJoinOfferError::NotEligible);
        assert_eq!(
            (policy.code(), policy.message()),
            (
                Code::Unimplemented,
                "policy not yet supported in this version"
            )
        );
        assert_eq!(
            (verify.code(), verify.message()),
            (Code::NotFound, "allowed-domain entry not found")
        );
        assert_eq!(
            (join.code(), join.message()),
            (
                Code::PermissionDenied,
                "you are not currently eligible to join this organisation"
            )
        );
    }

    #[test]
    fn duplicate_member_write_surfaces_the_database_conflict_message() {
        let response = to_status(
            DbError::AlreadyExists("member already exists in this organisation".into()).into(),
        );
        assert_eq!(
            (response.code(), response.message()),
            (
                Code::AlreadyExists,
                "member already exists in this organisation"
            )
        );
    }
}
