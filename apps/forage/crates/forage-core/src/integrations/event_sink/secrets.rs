use std::collections::HashMap;
use std::fmt;
use std::sync::Mutex;

pub const MAX_SECRET_NAME: usize = 128;

pub const MAX_SECRET_VALUE: usize = 64 * 1024;

pub fn validate_secret_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= MAX_SECRET_NAME
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
}

pub struct SecretValue(zeroize::Zeroizing<String>);

impl SecretValue {
    pub fn new(value: String) -> Self {
        Self(zeroize::Zeroizing::new(value))
    }

    pub fn expose(&self) -> &str {
        &self.0
    }
}

impl fmt::Debug for SecretValue {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("SecretValue(..)")
    }
}

impl fmt::Display for SecretValue {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("[redacted]")
    }
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum SecretError {
    #[error("the secret '{0}' does not exist in this organisation")]
    NotFound(String),
    /// Forest refused the request for a reason a retry cannot fix (the
    /// secret store is off, the service key is wrong, the request is invalid).
    #[error("the secret '{0}' was refused: {1}")]
    Rejected(String, String),
    /// Forest could not be reached or failed; worth retrying.
    #[error("the secret '{0}' could not be read: {1}")]
    Unavailable(String, String),
}

/// Resolves one of an organisation's own secrets. `purpose` is recorded by
/// Forest in the secret's audit trail; it never selects another organisation.
#[async_trait::async_trait]
pub trait SecretResolver: Send + Sync {
    async fn resolve(
        &self,
        organisation: &str,
        name: &str,
        purpose: &str,
    ) -> Result<SecretValue, SecretError>;
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedSecret {
    pub organisation: String,
    pub name: String,
    pub purpose: String,
}

#[derive(Default)]
pub struct InMemorySecretResolver {
    values: Mutex<HashMap<(String, String), String>>,
    resolved: Mutex<Vec<ResolvedSecret>>,
}

impl InMemorySecretResolver {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn with_secret(self, organisation: &str, name: &str, value: &str) -> Self {
        self.values
            .lock()
            .expect("secret map")
            .insert((organisation.into(), name.into()), value.into());
        self
    }

    pub fn resolved(&self) -> Vec<ResolvedSecret> {
        self.resolved.lock().expect("resolved log").clone()
    }
}

#[async_trait::async_trait]
impl SecretResolver for InMemorySecretResolver {
    async fn resolve(
        &self,
        organisation: &str,
        name: &str,
        purpose: &str,
    ) -> Result<SecretValue, SecretError> {
        self.resolved
            .lock()
            .expect("resolved log")
            .push(ResolvedSecret {
                organisation: organisation.into(),
                name: name.into(),
                purpose: purpose.into(),
            });
        self.values
            .lock()
            .expect("secret map")
            .get(&(organisation.to_string(), name.to_string()))
            .map(|v| SecretValue::new(v.clone()))
            .ok_or_else(|| SecretError::NotFound(name.to_string()))
    }
}
