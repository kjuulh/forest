use forest_domain::releases::projection_settings::Invalid;

#[derive(Debug, thiserror::Error)]
pub enum ChangeError {
    #[error("projection settings revision has changed")]
    Conflict,
    #[error("{0}")]
    Invalid(&'static str),
    #[error("the selected projection generation is not ready")]
    NotReady,
    #[error(transparent)]
    Store(#[from] anyhow::Error),
}

impl From<Invalid> for ChangeError {
    fn from(Invalid(message): Invalid) -> Self {
        Self::Invalid(message)
    }
}
