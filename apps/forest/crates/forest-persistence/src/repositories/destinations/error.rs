#[derive(Debug, thiserror::Error)]
pub enum MetadataError {
    #[error(transparent)]
    Lookup(#[from] anyhow::Error),
    #[error("destination not found")]
    MissingDestination,
    #[error("destination has no metadata key '{0}'")]
    MissingKey(String),
}
