use uuid::Uuid;

pub enum OrganisationLookup {
    Id(Uuid),
    Name(String),
}

pub struct OrganisationRow {
    pub id: Uuid,
    pub name: String,
    pub created_at: chrono::DateTime<chrono::Utc>,
    pub updated_at: chrono::DateTime<chrono::Utc>,
}

pub struct OrganisationMemberRow {
    pub organisation_id: Uuid,
    pub user_id: Uuid,
    pub role: String,
    pub created_at: chrono::DateTime<chrono::Utc>,
    pub updated_at: chrono::DateTime<chrono::Utc>,
}

pub struct OrganisationMemberWithUsernameRow {
    pub organisation_id: Uuid,
    pub user_id: Uuid,
    pub username: String,
    pub role: String,
    pub created_at: chrono::DateTime<chrono::Utc>,
    pub updated_at: chrono::DateTime<chrono::Utc>,
}

pub struct OrganisationWithRoleRow {
    pub id: Uuid,
    pub name: String,
    pub created_at: chrono::DateTime<chrono::Utc>,
    pub updated_at: chrono::DateTime<chrono::Utc>,
    pub role: String,
}

pub struct AllowedDomainRow {
    pub organisation_id: Uuid,
    pub domain: String,
    pub policy: String,
    pub dns_verification_token: String,
    pub dns_verified_at: Option<chrono::DateTime<chrono::Utc>>,
    pub created_at: chrono::DateTime<chrono::Utc>,
    pub created_by: Uuid,
}

pub struct JoinOfferRow {
    pub organisation_id: Uuid,
    pub organisation_name: String,
    pub matched_domain: String,
}

pub struct Page<T> {
    pub rows: Vec<T>,
    pub total_count: i64,
}

pub struct VisibilityRecord {
    pub organisation: String,
    pub project: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VerifyAllowedDomainOutcome {
    Verified,
    AlreadyVerified,
    Missing,
}

pub struct AcceptedJoinOffer {
    pub member: OrganisationMemberWithUsernameRow,
    pub matched_domain: String,
}
