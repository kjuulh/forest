use std::convert::Infallible;

use axum::{
    body::Body,
    http::{HeaderMap, StatusCode, header},
    response::{IntoResponse, Response},
};

use forest_domain::protected_terraform_state::Operation;
use forest_persistence::terraform_state::StateError;

use crate::commands::write_terraform_state::{Error, StateRequest, http::HttpStateError};

impl StateRequest<'_> {
    pub async fn http_get(&self, headers: &HeaderMap) -> Result<Response, HttpStateError> {
        let auth = self.admit(headers, Operation::Read)?;
        let delivery = match self.read(auth.as_ref()).await {
            Err(Error::State(StateError::AmbiguousCommit)) => {
                return Ok((
                    StatusCode::SERVICE_UNAVAILABLE,
                    [(header::CACHE_CONTROL, "no-store")],
                )
                    .into_response());
            }
            result => result?.ok_or(HttpStateError::Missing)?,
        };
        let stream = futures::stream::unfold(delivery, |mut delivery| async move {
            if let Some(bytes) = delivery.bytes.take() {
                return Some((Ok::<_, Infallible>(bytes), delivery));
            }
            delivery.finish(true).await;
            None
        });
        Ok((
            [
                (header::CONTENT_TYPE, "application/json"),
                (header::CACHE_CONTROL, "no-store"),
            ],
            Body::from_stream(stream),
        )
            .into_response())
    }
}
