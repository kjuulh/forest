use std::fmt;
use std::sync::LazyLock;
use std::time::Duration;

use reqwest::header::{HeaderMap, HeaderValue};
use reqwest::{Client, RequestBuilder, Response, StatusCode};
use serde::Deserialize;
use serde::de::DeserializeOwned;

// Keep membership/OAuth unchanged. These effects must not redirect, retry,
// or route credentials through a proxy inherited from the environment.
static CLIENT: LazyLock<Result<Client, GitHubAnnotationError>> = LazyLock::new(|| {
    Client::builder()
        .timeout(Duration::from_secs(10))
        .redirect(reqwest::redirect::Policy::none())
        .retry(reqwest::retry::never())
        .no_proxy()
        .build()
        .map_err(|_| GitHubAnnotationError::ClientUnavailable)
});

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RateLimitKind {
    Primary,
    Secondary,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RateLimit {
    pub kind: RateLimitKind,
    pub retry_after_seconds: Option<u64>,
    pub reset_unix_seconds: Option<u64>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GitHubAnnotationError {
    InvalidAppId,
    InvalidApiBase,
    ClientUnavailable,
    RenderTargetMismatch,
    Transport,
    PermissionDenied,
    RateLimited(RateLimit),
    Rejected(StatusCode),
    InvalidResponse,
    ReconciliationLimit,
    CompletedCheck,
    StalePublication,
    /// A mutation may have applied. Reconcile before making another attempt.
    AmbiguousWrite,
}

impl fmt::Display for GitHubAnnotationError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::InvalidAppId => "GitHub annotation requires a positive numeric App ID",
            Self::InvalidApiBase => "GitHub annotation API base is invalid",
            Self::ClientUnavailable => "GitHub annotation client could not be initialized",
            Self::RenderTargetMismatch => {
                "GitHub annotation was rendered for a different PR target"
            }
            Self::Transport => "GitHub annotation request failed before publication",
            Self::PermissionDenied => "GitHub denied annotation access",
            Self::RateLimited(_) => "GitHub rate limited the annotation request",
            Self::Rejected(status) => {
                return write!(
                    f,
                    "GitHub rejected the annotation request (HTTP {})",
                    status.as_u16()
                );
            }
            Self::InvalidResponse => {
                "GitHub annotation response did not match the expected shape or scope"
            }
            Self::ReconciliationLimit => {
                "GitHub annotation absence could not be established within 500 entries"
            }
            Self::CompletedCheck => {
                "GitHub check is already completed; use a new lifecycle generation"
            }
            Self::StalePublication => {
                "GitHub publication lost its current PR or integration consent"
            }
            Self::AmbiguousWrite => {
                "GitHub annotation write outcome is unknown; reconcile before retrying"
            }
        })
    }
}

impl std::error::Error for GitHubAnnotationError {}

pub(super) fn client_for(api_base: &str) -> Result<&'static Client, GitHubAnnotationError> {
    validate_api_base(api_base)?;
    CLIENT.as_ref().map_err(|&err| err)
}

fn validate_api_base(base: &str) -> Result<(), GitHubAnnotationError> {
    let base = reqwest::Url::parse(base).map_err(|_| GitHubAnnotationError::InvalidApiBase)?;
    let secure_transport = match base.scheme() {
        "https" => true,
        #[cfg(test)]
        "http" => base.host_str().is_some_and(|host| {
            host.trim_matches(['[', ']'])
                .parse::<std::net::IpAddr>()
                .is_ok_and(|ip| ip.is_loopback())
        }),
        _ => false,
    };
    if !secure_transport
        || base.host().is_none()
        || !base.username().is_empty()
        || base.password().is_some()
        || base.query().is_some()
        || base.fragment().is_some()
    {
        return Err(GitHubAnnotationError::InvalidApiBase);
    }
    Ok(())
}

pub(super) fn has_next_link(headers: &HeaderMap) -> Result<bool, GitHubAnnotationError> {
    for value in headers.get_all(reqwest::header::LINK) {
        let value = value
            .to_str()
            .map_err(|_| GitHubAnnotationError::InvalidResponse)?;
        // Only consume the pagination hint. Never send credentials to a provider-supplied URL.
        if value.contains("rel=\"next\"") || value.contains("rel=next") {
            return Ok(true);
        }
    }
    Ok(false)
}

pub(super) fn github_headers(request: RequestBuilder) -> RequestBuilder {
    request
        .header("Accept", "application/vnd.github+json")
        .header("User-Agent", "Forest")
        .header("X-GitHub-Api-Version", "2022-11-28")
}

pub(super) async fn read_json<T: DeserializeOwned>(
    response: Response,
) -> Result<T, GitHubAnnotationError> {
    response.json().await.map_err(|err| {
        if err.is_decode() {
            GitHubAnnotationError::InvalidResponse
        } else {
            GitHubAnnotationError::Transport
        }
    })
}

pub(super) async fn read_bounded_json<T: DeserializeOwned>(
    mut response: Response,
    limit: usize,
) -> Result<T, GitHubAnnotationError> {
    if response
        .content_length()
        .is_some_and(|size| size > limit as u64)
    {
        return Err(GitHubAnnotationError::InvalidResponse);
    }
    let mut body = Vec::new();
    while let Some(chunk) = response
        .chunk()
        .await
        .map_err(|_| GitHubAnnotationError::Transport)?
    {
        if chunk.len() > limit - body.len() {
            return Err(GitHubAnnotationError::InvalidResponse);
        }
        body.extend_from_slice(&chunk);
    }
    serde_json::from_slice(&body).map_err(|_| GitHubAnnotationError::InvalidResponse)
}

pub(super) async fn read_response(
    request: RequestBuilder,
    status: StatusCode,
) -> Result<Response, GitHubAnnotationError> {
    send(request, status, false).await
}

pub(super) async fn mutate<T: DeserializeOwned>(
    request: RequestBuilder,
    status: StatusCode,
) -> Result<T, GitHubAnnotationError> {
    send(request, status, true)
        .await?
        .json()
        .await
        .map_err(|_| GitHubAnnotationError::AmbiguousWrite)
}

async fn send(
    request: RequestBuilder,
    expected: StatusCode,
    mutation: bool,
) -> Result<Response, GitHubAnnotationError> {
    let mut response = request.send().await.map_err(|_| {
        if mutation {
            GitHubAnnotationError::AmbiguousWrite
        } else {
            GitHubAnnotationError::Transport
        }
    })?;
    let status = response.status();
    if status == expected {
        return Ok(response);
    }
    if let Some(limit) = rate_limit(&mut response).await {
        return Err(GitHubAnnotationError::RateLimited(limit));
    }
    Err(classify_status(status, mutation))
}

fn classify_status(status: StatusCode, mutation: bool) -> GitHubAnnotationError {
    match status {
        StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN => GitHubAnnotationError::PermissionDenied,
        status
            if mutation && (!status.is_client_error() || status == StatusCode::REQUEST_TIMEOUT) =>
        {
            GitHubAnnotationError::AmbiguousWrite
        }
        status if status.is_success() => GitHubAnnotationError::InvalidResponse,
        status => GitHubAnnotationError::Rejected(status),
    }
}

async fn rate_limit(response: &mut Response) -> Option<RateLimit> {
    let status = response.status();
    if !matches!(
        status,
        StatusCode::FORBIDDEN | StatusCode::TOO_MANY_REQUESTS
    ) {
        return None;
    }
    let headers = response.headers();
    let remaining = header_number(headers, "x-ratelimit-remaining");
    let reset_unix_seconds = header_number(headers, "x-ratelimit-reset");
    let retry_after_seconds = headers
        .get(reqwest::header::RETRY_AFTER)
        .and_then(retry_after);
    let kind = match (remaining, status, retry_after_seconds) {
        (Some(0), _, _) => RateLimitKind::Primary,
        (_, StatusCode::TOO_MANY_REQUESTS, _) | (_, _, Some(_)) => RateLimitKind::Secondary,
        _ if secondary_limit_message(response).await => RateLimitKind::Secondary,
        _ => return None,
    };
    Some(RateLimit {
        kind,
        retry_after_seconds,
        reset_unix_seconds,
    })
}

fn header_number(headers: &HeaderMap, name: &'static str) -> Option<u64> {
    headers.get(name)?.to_str().ok()?.parse().ok()
}

fn retry_after(value: &HeaderValue) -> Option<u64> {
    let value = value.to_str().ok()?;
    value.parse().ok().or_else(|| {
        let retry_at = chrono::DateTime::parse_from_rfc2822(value)
            .ok()?
            .timestamp();
        Some(
            retry_at
                .saturating_sub(chrono::Utc::now().timestamp())
                .max(0) as u64,
        )
    })
}

async fn secondary_limit_message(response: &mut Response) -> bool {
    #[derive(Deserialize)]
    struct Failure {
        message: String,
    }
    // A secondary-limit 403 need not carry Retry-After. Read a bounded error
    // document only to classify it; never retain or return the message.
    const MAX_ERROR_BYTES: usize = 4096;
    let mut body = Vec::new();
    loop {
        match response.chunk().await {
            Ok(Some(chunk)) if body.len() + chunk.len() <= MAX_ERROR_BYTES => {
                body.extend_from_slice(&chunk)
            }
            Ok(None) => break,
            _ => return false,
        }
    }
    serde_json::from_slice::<Failure>(&body).is_ok_and(|failure| {
        let message = failure.message.to_ascii_lowercase();
        message.contains("secondary rate limit") || message.contains("abuse detection")
    })
}
