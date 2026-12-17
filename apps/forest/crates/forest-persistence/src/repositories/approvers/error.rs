#[derive(Debug, thiserror::Error)]
pub enum ApproverCheckError {
    #[error("{0}")]
    Invalid(String),
    #[error(transparent)]
    Lookup(anyhow::Error),
}
