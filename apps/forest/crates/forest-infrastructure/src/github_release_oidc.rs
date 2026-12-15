//! Verify signed GitHub Actions identity for release provenance. This module
//! keeps HTTP key refresh separate from verification. Only the pinned GitHub
//! issuer may supply keys; tokens never name a key source. Identity alone is not release
//! authority or proof of artifact bytes, nor does it confer upload or apply access.

use std::collections::HashMap;
use std::num::NonZeroU64;

use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use ring::signature::{RSA_PKCS1_2048_8192_SHA256, RsaPublicKeyComponents};
use serde::Deserialize;

mod key_cache;
pub use key_cache::{CacheError, IssuerKeyCache};

pub const ISSUER: &str = "https://token.actions.githubusercontent.com";
pub const JWKS_URI: &str = "https://token.actions.githubusercontent.com/.well-known/jwks";
const MAX_RECORD: usize = 16 * 1024;
const MAIN: &str = "refs/heads/main";

/// The adoption principal is the configured tenant's registered repository
/// and both exact workflow files, not a workflow address read from a request.
pub struct Producer<'a> {
    pub audience: &'a str,
    pub repository_id: NonZeroU64,
    pub owner_id: NonZeroU64,
    /// `<owner>/<repo>/.github/workflows/<file>@refs/heads/main`.
    pub caller_ref: &'a str,
    /// `<owner>/<repo>/.github/workflows/<file>` without an `@ref`.
    pub reusable_path: &'a str,
    /// Full commit of the workflow file the caller must pin in `uses`.
    pub reusable_sha: &'a str,
}

/// Retains no token, actor, PR content, or arbitrary token fields. A future
/// receiver must bind the uploaded digest and enforce replay rules separately.
#[derive(Debug, PartialEq, Eq)]
pub struct VerifiedRun {
    repository_id: NonZeroU64,
    run_id: NonZeroU64,
    run_attempt: NonZeroU64,
    commit: String,
}

impl VerifiedRun {
    pub fn repository_id(&self) -> NonZeroU64 {
        self.repository_id
    }
    pub fn run_id(&self) -> NonZeroU64 {
        self.run_id
    }
    pub fn run_attempt(&self) -> NonZeroU64 {
        self.run_attempt
    }
    pub fn commit(&self) -> &str {
        &self.commit
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum VerifyError {
    #[error("invalid GitHub OIDC key set")]
    InvalidKeys,
    #[error("invalid GitHub OIDC token")]
    InvalidToken,
    #[error("unknown GitHub OIDC signing key")]
    UnknownKey,
    #[error("invalid GitHub OIDC signature")]
    InvalidSignature,
    #[error("GitHub OIDC token is outside its validity window")]
    InvalidWindow,
    #[error("GitHub OIDC identity does not match the registered producer")]
    UnregisteredProducer,
}

pub struct IssuerKeys(HashMap<String, RsaPublicKeyComponents<Vec<u8>>>);

#[derive(Deserialize)]
struct JwkSet {
    keys: Vec<Jwk>,
}

#[derive(Deserialize)]
struct Jwk {
    kid: String,
    kty: String,
    alg: String,
    #[serde(rename = "use")]
    purpose: String,
    n: String,
    e: String,
}

#[derive(Deserialize)]
struct Header {
    alg: String,
    kid: String,
    #[serde(default)]
    crit: Vec<String>,
}

#[derive(Deserialize)]
#[serde(untagged)]
enum Protected {
    Bool(bool),
    String(String),
}

impl Protected {
    fn protected(&self) -> bool {
        matches!(self, Self::Bool(true)) || matches!(self, Self::String(value) if value == "true")
    }
}

#[derive(Deserialize)]
struct Claims {
    iss: String,
    aud: String,
    exp: i64,
    iat: i64,
    nbf: i64,
    #[serde(deserialize_with = "decimal_id")]
    repository_id: NonZeroU64,
    #[serde(deserialize_with = "decimal_id")]
    repository_owner_id: NonZeroU64,
    #[serde(deserialize_with = "decimal_id")]
    run_id: NonZeroU64,
    #[serde(deserialize_with = "decimal_id")]
    run_attempt: NonZeroU64,
    #[serde(rename = "ref")]
    git_ref: String,
    ref_type: String,
    ref_protected: Protected,
    event_name: String,
    sha: String,
    workflow_ref: String,
    workflow_sha: String,
    job_workflow_ref: String,
    job_workflow_sha: String,
}

impl IssuerKeys {
    /// Parse only the body from the server's authenticated fetch of `JWKS_URI`.
    /// Unknown key handling and bounded refresh are the caller's responsibility.
    pub fn from_github_jwks(body: &[u8]) -> Result<Self, VerifyError> {
        use VerifyError::InvalidKeys;
        if body.len() > MAX_RECORD {
            return Err(InvalidKeys);
        }
        let response: JwkSet = serde_json::from_slice(body).map_err(|_| InvalidKeys)?;
        let mut keys = HashMap::with_capacity(response.keys.len());
        for key in response.keys {
            if key.kty != "RSA" || key.alg != "RS256" || key.purpose != "sig" || key.kid.is_empty()
            {
                return Err(InvalidKeys);
            }
            let n = URL_SAFE_NO_PAD.decode(key.n).map_err(|_| InvalidKeys)?;
            let e = URL_SAFE_NO_PAD.decode(key.e).map_err(|_| InvalidKeys)?;
            if !(256..=1024).contains(&n.len())
                || !(1..=4).contains(&e.len())
                || keys
                    .insert(key.kid, RsaPublicKeyComponents { n, e })
                    .is_some()
            {
                return Err(InvalidKeys);
            }
        }
        if keys.is_empty() {
            return Err(InvalidKeys);
        }
        Ok(Self(keys))
    }

    pub fn verify(
        &self,
        token: &str,
        producer: &Producer<'_>,
        unix_now: i64,
    ) -> Result<VerifiedRun, VerifyError> {
        use VerifyError::InvalidToken;
        if token.len() > MAX_RECORD {
            return Err(InvalidToken);
        }
        let (signed, signature) = token.rsplit_once('.').ok_or(InvalidToken)?;
        let (header, claims) = signed.split_once('.').ok_or(InvalidToken)?;
        let header: Header = decode_json(header)?;
        if header.alg != "RS256" || !header.crit.is_empty() || header.kid.is_empty() {
            return Err(InvalidToken);
        }
        let key = self.0.get(&header.kid).ok_or(VerifyError::UnknownKey)?;
        let signature = URL_SAFE_NO_PAD
            .decode(signature)
            .map_err(|_| InvalidToken)?;
        key.verify(&RSA_PKCS1_2048_8192_SHA256, signed.as_bytes(), &signature)
            .map_err(|_| VerifyError::InvalidSignature)?;
        let claims: Claims = decode_json(claims)?;
        claims.bind(producer, unix_now)
    }
}

impl Claims {
    fn bind(self, producer: &Producer<'_>, unix_now: i64) -> Result<VerifiedRun, VerifyError> {
        if self.iat > unix_now || self.nbf > unix_now || self.exp <= unix_now {
            return Err(VerifyError::InvalidWindow);
        }
        if self.iss != ISSUER
            || self.aud != producer.audience
            || producer.audience.is_empty()
            || self.repository_id != producer.repository_id
            || self.repository_owner_id != producer.owner_id
            || self.git_ref != MAIN
            || self.ref_type != "branch"
            || self.event_name != "push"
            || !self.ref_protected.protected()
            || !git_sha(&self.sha)
            || self.workflow_ref != producer.caller_ref
            || self.workflow_sha != self.sha
            || !producer.caller_ref.ends_with("@refs/heads/main")
            || !git_sha(producer.reusable_sha)
            || self.job_workflow_sha != producer.reusable_sha
            || self.job_workflow_ref.rsplit_once('@')
                != Some((producer.reusable_path, producer.reusable_sha))
        {
            return Err(VerifyError::UnregisteredProducer);
        }
        Ok(VerifiedRun {
            repository_id: self.repository_id,
            run_id: self.run_id,
            run_attempt: self.run_attempt,
            commit: self.sha,
        })
    }
}

fn decode_json<T: serde::de::DeserializeOwned>(input: &str) -> Result<T, VerifyError> {
    let decoded = URL_SAFE_NO_PAD
        .decode(input)
        .map_err(|_| VerifyError::InvalidToken)?;
    serde_json::from_slice(&decoded).map_err(|_| VerifyError::InvalidToken)
}

fn decimal_id<'de, D: serde::Deserializer<'de>>(de: D) -> Result<NonZeroU64, D::Error> {
    let id = String::deserialize(de)?;
    if !id.bytes().all(|b| b.is_ascii_digit()) {
        return Err(serde::de::Error::custom("invalid decimal ID"));
    }
    id.parse().map_err(serde::de::Error::custom)
}

fn git_sha(sha: &str) -> bool {
    sha.len() == 40
        && sha
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

#[cfg(test)]
mod tests;
