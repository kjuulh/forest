#[derive(Debug, thiserror::Error)]
pub enum EnvironmentsError {
    #[error("environment not found")]
    MissingOnGet,
    #[error("environment not found")]
    NotFound,
    #[error("lookup failed")]
    OwnershipLookup(#[source] sqlx::Error),
    #[error(transparent)]
    Internal(#[from] anyhow::Error),
}
