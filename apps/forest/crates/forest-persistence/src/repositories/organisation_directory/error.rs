use forest_domain::organisation_domains::AllowedDomainError;

#[derive(Debug, thiserror::Error)]
pub enum AllowedDomainServiceError {
    #[error(transparent)]
    Invalid(#[from] AllowedDomainError),
    #[error("policy not yet supported in this version")]
    PolicyNotYetSupported,
    #[error("domain is already allowed for this organisation")]
    AlreadyExists,
    #[error("you are not a member of this organisation")]
    NotMember,
    #[error("only admins can perform this action")]
    NotAdmin,
    #[error(transparent)]
    Other(anyhow::Error),
}

impl AllowedDomainServiceError {
    pub fn other<E: Into<anyhow::Error>>(e: E) -> Self {
        Self::Other(e.into())
    }
}

#[derive(Debug, thiserror::Error)]
pub enum MembershipError {
    #[error("you are not a member of this organisation")]
    NotMember,
    #[error("only admins can perform this action")]
    NotAdmin,
    #[error(transparent)]
    Db(anyhow::Error),
}

impl MembershipError {
    pub fn into_legacy(self) -> anyhow::Error {
        match self {
            Self::Db(err) => err,
            other => anyhow::anyhow!("{other}"),
        }
    }
}

impl From<MembershipError> for AllowedDomainServiceError {
    fn from(e: MembershipError) -> Self {
        match e {
            MembershipError::NotMember => Self::NotMember,
            MembershipError::NotAdmin => Self::NotAdmin,
            MembershipError::Db(e) => Self::Other(e),
        }
    }
}

#[derive(Debug, thiserror::Error)]
pub enum VerifyAllowedDomainError {
    #[error(transparent)]
    Invalid(AllowedDomainError),
    #[error("you are not a member of this organisation")]
    NotMember,
    #[error("only admins can verify domains")]
    NotAdmin,
    #[error("allowed-domain entry not found")]
    NotFound,
    #[error("DNS lookup failed: {0}")]
    DnsLookup(anyhow::Error),
    #[error(transparent)]
    Other(anyhow::Error),
}

impl VerifyAllowedDomainError {
    pub fn from_membership(e: MembershipError) -> Self {
        match e {
            MembershipError::NotMember => Self::NotMember,
            MembershipError::NotAdmin => Self::NotAdmin,
            MembershipError::Db(e) => Self::Other(e),
        }
    }
}

#[derive(Debug, thiserror::Error)]
pub enum AcceptJoinOfferError {
    #[error("you are not currently eligible to join this organisation")]
    NotEligible,
    #[error(transparent)]
    Other(anyhow::Error),
}

#[derive(Debug, thiserror::Error)]
pub enum VisibilityReadError {
    #[error("failed to read organisation visibility")]
    Organisation(#[source] sqlx::Error),
    #[error("failed to read project visibility")]
    Project(#[source] sqlx::Error),
    #[error("project not found")]
    ProjectNotFound,
}
