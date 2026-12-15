use std::sync::{Arc, RwLock};
use std::time::{Duration, Instant, SystemTime};

use reqwest::{Client, Response, StatusCode};
use tokio::sync::Mutex;

use super::{IssuerKeys, JWKS_URI, MAX_RECORD, Producer, VerifiedRun, VerifyError};

const FETCH_TIMEOUT: Duration = Duration::from_secs(5);
const REFRESH_INTERVAL: Duration = Duration::from_secs(5 * 60);
const MAX_KEY_AGE: Duration = Duration::from_secs(10 * 60);
const RETRY_DELAY: Duration = Duration::from_secs(30);

#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum CacheError {
    #[error("could not initialise the GitHub OIDC key client")]
    Client,
    #[error("could not fetch GitHub OIDC keys")]
    Fetch,
    #[error("GitHub OIDC keys are not current")]
    Stale,
    #[error(transparent)]
    Verify(#[from] VerifyError),
}

#[derive(Default)]
struct State {
    next_fetch: Option<Instant>,
    keys: Option<(Instant, Arc<IssuerKeys>)>,
}

/// The component refreshes this cache independently of incoming requests.
/// Verification never does I/O or schedules refresh, including on an unknown
/// key ID. A failed refresh cannot extend the age of the last trusted keys.
pub struct IssuerKeyCache {
    client: Client,
    state: RwLock<State>,
    refresh: Mutex<()>,
}

impl IssuerKeyCache {
    pub fn new() -> Result<Self, CacheError> {
        Self::with_transport(true)
    }

    fn with_transport(https_only: bool) -> Result<Self, CacheError> {
        let client = Client::builder()
            .https_only(https_only)
            .redirect(reqwest::redirect::Policy::none())
            .retry(reqwest::retry::never())
            .no_proxy()
            .timeout(FETCH_TIMEOUT)
            .build()
            .map_err(|_| CacheError::Client)?;
        Ok(Self {
            client,
            state: RwLock::new(State::default()),
            refresh: Mutex::new(()),
        })
    }

    /// Refresh if due. `false` means another refresh is in flight or the
    /// next scheduled attempt has not arrived. Only the fixed HTTPS issuer is
    /// reachable from this public API.
    pub async fn refresh_if_due(&self) -> Result<bool, CacheError> {
        self.refresh_from(JWKS_URI).await
    }

    async fn refresh_from(&self, url: &str) -> Result<bool, CacheError> {
        let Ok(_active) = self.refresh.try_lock() else {
            return Ok(false);
        };
        let now = Instant::now();
        {
            let mut state = self.state.write().expect("cache writer does not panic");
            if state.next_fetch.is_some_and(|next| now < next) {
                return Ok(false);
            }
            // Cancelled refreshes are also paced. No synchronous retry loop.
            state.next_fetch = Some(now + RETRY_DELAY);
        }
        let response = self
            .client
            .get(url)
            .send()
            .await
            .map_err(|_| CacheError::Fetch)?;
        if response.status() != StatusCode::OK {
            if matches!(
                response.status(),
                StatusCode::TOO_MANY_REQUESTS | StatusCode::SERVICE_UNAVAILABLE
            ) {
                self.defer(retry_after(&response).unwrap_or_default().max(RETRY_DELAY));
            }
            return Err(CacheError::Fetch);
        }
        let keys = collect_keys(response).await?;
        let fetched = Instant::now();
        let mut state = self.state.write().expect("cache writer does not panic");
        state.keys = Some((fetched + MAX_KEY_AGE, Arc::new(keys)));
        state.next_fetch = Some(fetched + REFRESH_INTERVAL);
        Ok(true)
    }

    fn defer(&self, delay: Duration) {
        // Honour representable hints without extending existing key validity.
        // An unrepresentable delay still suppresses refresh for a full day.
        let now = Instant::now();
        let next = now
            .checked_add(delay)
            .unwrap_or_else(|| now + Duration::from_secs(24 * 60 * 60));
        self.state
            .write()
            .expect("cache writer does not panic")
            .next_fetch = Some(next);
    }

    pub fn verify(
        &self,
        token: &str,
        producer: &Producer<'_>,
        unix_now: i64,
    ) -> Result<VerifiedRun, CacheError> {
        let keys = {
            let state = self.state.read().expect("cache writer does not panic");
            match &state.keys {
                Some((expires, keys)) if Instant::now() < *expires => Arc::clone(keys),
                _ => return Err(CacheError::Stale),
            }
        };
        let verified = keys.verify(token, producer, unix_now)?;
        // RSA runs outside the lock. A rotation or expiry during verification
        // must not return success on a snapshot that is no longer current.
        let state = self.state.read().expect("cache writer does not panic");
        match &state.keys {
            Some((expires, current))
                if Instant::now() < *expires && Arc::ptr_eq(&keys, current) =>
            {
                Ok(verified)
            }
            _ => Err(CacheError::Stale),
        }
    }
}

async fn collect_keys(mut response: Response) -> Result<IssuerKeys, CacheError> {
    if response
        .content_length()
        .is_some_and(|length| length > MAX_RECORD as u64)
    {
        return Err(VerifyError::InvalidKeys.into());
    }
    let mut body = Vec::new();
    while let Some(chunk) = response.chunk().await.map_err(|_| CacheError::Fetch)? {
        if chunk.len() > MAX_RECORD - body.len() {
            return Err(VerifyError::InvalidKeys.into());
        }
        body.extend_from_slice(&chunk);
    }
    IssuerKeys::from_github_jwks(&body).map_err(Into::into)
}

fn retry_after(response: &Response) -> Option<Duration> {
    let value = response
        .headers()
        .get(reqwest::header::RETRY_AFTER)?
        .to_str()
        .ok()?;
    if let Ok(seconds) = value.parse::<u64>() {
        return Some(Duration::from_secs(seconds));
    }
    Some(
        httpdate::parse_http_date(value)
            .ok()?
            .duration_since(SystemTime::now())
            .unwrap_or_default(),
    )
}

#[cfg(test)]
mod tests;
