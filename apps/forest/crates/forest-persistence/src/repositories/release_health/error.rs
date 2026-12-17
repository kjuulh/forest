#[derive(Debug, thiserror::Error)]
pub enum ReleaseHealthError {
    #[error(transparent)]
    Internal(#[from] anyhow::Error),
}
