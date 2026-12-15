use axum::{
    Json,
    body::Bytes,
    extract::{FromRequest, Query, Request},
    http::{StatusCode, header},
    response::{IntoResponse, Response},
};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use super::{
    BlobError, EnvelopeError, Error, MutationError, Operation, Revision, StateError, StateRequest,
};

#[derive(Debug)]
pub enum HttpStateError {
    Invalid,
    TooLarge,
    Missing,
    Unauthorized,
    Held,
    Conflict,
    Integrity,
    Unavailable,
}

impl From<Error> for HttpStateError {
    fn from(error: Error) -> Self {
        match error {
            Error::State(StateError::Unauthorized) => Self::Unauthorized,
            Error::State(StateError::Refused(MutationError::Held)) => Self::Held,
            Error::State(StateError::Conflict | StateError::Refused(_)) => Self::Conflict,
            Error::State(StateError::Integrity)
            | Error::Blob(BlobError::Integrity)
            | Error::Envelope(EnvelopeError::Integrity) => Self::Integrity,
            _ => Self::Unavailable,
        }
    }
}

impl IntoResponse for HttpStateError {
    fn into_response(self) -> Response {
        match self {
            Self::Invalid => {
                (StatusCode::BAD_REQUEST, "invalid protected state request").into_response()
            }
            Self::TooLarge => (
                StatusCode::PAYLOAD_TOO_LARGE,
                "protected state request is too large",
            )
                .into_response(),
            Self::Missing => (StatusCode::NOT_FOUND, "no protected state found").into_response(),
            Self::Unauthorized => (
                StatusCode::UNAUTHORIZED,
                [(
                    header::WWW_AUTHENTICATE,
                    "Basic realm=\"forest-terraform-v1\"",
                )],
                "a credential for this state is required",
            )
                .into_response(),
            Self::Held => (
                StatusCode::SERVICE_UNAVAILABLE,
                [(header::RETRY_AFTER, "60")],
                "protected state is held",
            )
                .into_response(),
            Self::Conflict => (StatusCode::CONFLICT, "protected state changed").into_response(),
            Self::Integrity => (
                StatusCode::INTERNAL_SERVER_ERROR,
                "protected state failed integrity verification",
            )
                .into_response(),
            Self::Unavailable => (
                StatusCode::SERVICE_UNAVAILABLE,
                [(header::RETRY_AFTER, "10")],
                "protected state is unavailable",
            )
                .into_response(),
        }
    }
}

#[derive(Deserialize)]
struct LockId {
    #[serde(rename = "ID", alias = "lock_id")]
    id: Uuid,
}

#[derive(Serialize)]
#[serde(rename_all = "PascalCase")]
struct HeldLock {
    #[serde(rename = "ID")]
    id: Uuid,
    created: String,
}

async fn read_body(request: Request) -> Result<Bytes, HttpStateError> {
    Bytes::from_request(request, &()).await.map_err(|error| {
        if error.status() == StatusCode::PAYLOAD_TOO_LARGE {
            HttpStateError::TooLarge
        } else {
            HttpStateError::Invalid
        }
    })
}

impl StateRequest<'_> {
    pub async fn http_post(&self, request: Request) -> Result<Response, HttpStateError> {
        let auth = self.admit(request.headers(), Operation::Write)?;
        let Query(LockId { id }) =
            Query::try_from_uri(request.uri()).map_err(|_| HttpStateError::Invalid)?;
        let body = read_body(request).await?;
        let revision: Revision =
            serde_json::from_slice(&body).map_err(|_| HttpStateError::Invalid)?;
        self.publish(auth.as_ref(), id, revision, &body).await?;
        Ok(StatusCode::OK.into_response())
    }

    pub async fn http_lock(&self, request: Request) -> Result<Response, HttpStateError> {
        let auth = self.admit(request.headers(), Operation::Lock)?;
        let body = read_body(request).await?;
        let LockId { id } = serde_json::from_slice(&body).map_err(|_| HttpStateError::Invalid)?;
        match self.acquire(auth.as_ref(), id).await? {
            None => Ok(StatusCode::OK.into_response()),
            Some(lock) => Ok((
                StatusCode::CONFLICT,
                Json(HeldLock {
                    id: lock.id,
                    created: lock.created_at.to_rfc3339(),
                }),
            )
                .into_response()),
        }
    }

    pub async fn http_unlock(&self, request: Request) -> Result<Response, HttpStateError> {
        let auth = self.admit(request.headers(), Operation::Unlock)?;
        let body = read_body(request).await?;
        let LockId { id } = serde_json::from_slice(&body).map_err(|_| HttpStateError::Invalid)?;
        self.release(auth.as_ref(), id).await?;
        Ok(StatusCode::OK.into_response())
    }
}
