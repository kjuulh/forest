//! What an event-sink command can fail with, and the conversions its feature leans on. It lives
//! beside the read model rather than in it: a command error is not a query's concern.

use forest_domain::event_sinks::EventSinkError;

#[derive(Debug, thiserror::Error)]
pub enum EventSinksError {
    #[error("{0}")]
    Invalid(String),
    #[error("{0} not found")]
    NotFound(String),
    #[error("{0}")]
    AlreadyExists(String),
    #[error("the event sink changed while this request ran; read it again and retry")]
    Conflict,
    #[error(transparent)]
    Internal(#[from] anyhow::Error),
}

command_error_conversions!(EventSinksError);

impl EventSinksError {
    /// A refused command, in the store's wording.
    pub fn refused(e: EventSinkError, name: &str) -> Self {
        match e {
            EventSinkError::NotFound => Self::NotFound(format!("event sink '{name}'")),
            EventSinkError::AlreadyExists => Self::AlreadyExists(format!(
                "event sink '{name}' already exists with another definition; update or import it"
            )),
            EventSinkError::Invalid(m) => Self::Invalid(m),
        }
    }

    /// An invalid name or definition, in the store's wording: no sink to name.
    pub fn from_domain(e: EventSinkError) -> Self {
        match e {
            EventSinkError::NotFound => Self::NotFound("event sink".into()),
            EventSinkError::AlreadyExists => Self::AlreadyExists(e.to_string()),
            EventSinkError::Invalid(m) => Self::Invalid(m),
        }
    }
}
