#[derive(Debug, thiserror::Error)]
pub enum ReleaseSignalsError {
    #[error(transparent)]
    Internal(#[from] anyhow::Error),
}
