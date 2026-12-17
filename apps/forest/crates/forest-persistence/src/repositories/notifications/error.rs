#[derive(Debug, thiserror::Error)]
pub enum NotificationError {
    #[error(transparent)]
    Internal(#[from] anyhow::Error),
}

impl NotificationError {
    pub fn into_inner(self) -> anyhow::Error {
        let Self::Internal(error) = self;
        error
    }
}
