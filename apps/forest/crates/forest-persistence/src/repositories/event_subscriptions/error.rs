#[derive(Debug, thiserror::Error)]
pub enum EventSubscriptionsError {
    #[error(transparent)]
    Internal(#[from] anyhow::Error),
}
