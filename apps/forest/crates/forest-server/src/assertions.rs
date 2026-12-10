use std::time::{Duration, SystemTime, UNIX_EPOCH};

use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use ed25519_dalek::{Signer, SigningKey};
use hmac::{Hmac, Mac};
use sha2::{Digest, Sha256};

const KEY_LABEL: &[u8] = b"forest/assertions/ed25519-signing-key/v1";
const MAX_AUDIENCE_LEN: usize = 200;

pub const DEFAULT_TTL: Duration = Duration::from_secs(120);
pub const MIN_TTL: Duration = Duration::from_secs(30);
pub const MAX_TTL: Duration = Duration::from_secs(300);
pub const DEFAULT_AUDIENCE_PREFIXES: &[&str] = &["canopy-ops."];
pub const APP_PERMISSION: &str = "assertions:issue";
pub const MAX_APP_TOKEN_LIFETIME: Duration = Duration::from_secs(90 * 24 * 60 * 60);

#[derive(Clone)]
pub struct AssertionSettings {
    pub signing_key: Option<Vec<u8>>,
    pub issuer: Option<String>,
    pub audience_prefixes: Vec<String>,
}

impl std::fmt::Debug for AssertionSettings {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AssertionSettings")
            .field("issuer", &self.issuer)
            .field("audience_prefixes", &self.audience_prefixes)
            .finish_non_exhaustive()
    }
}

impl Default for AssertionSettings {
    fn default() -> Self {
        Self {
            signing_key: None,
            issuer: None,
            audience_prefixes: DEFAULT_AUDIENCE_PREFIXES
                .iter()
                .map(|p| p.to_string())
                .collect(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Subject {
    pub id: uuid::Uuid,
    pub actor_type: &'static str,
    pub username: String,
    pub email: Option<String>,
    pub organisations: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Issued {
    pub token: String,
    pub jti: String,
    pub expires_at: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum AudienceError {
    #[error("audience is required")]
    Empty,
    #[error("audience is longer than {MAX_AUDIENCE_LEN} characters")]
    TooLong,
    #[error("audience may only contain letters, digits and . _ : / -")]
    BadCharacters,
    #[error("forest does not issue assertions for this audience")]
    NotAllowed,
}

#[derive(Clone)]
pub struct AssertionSigner {
    key: SigningKey,
    kid: String,
    issuer: String,
    audience_prefixes: Vec<String>,
}

impl std::fmt::Debug for AssertionSigner {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AssertionSigner")
            .field("kid", &self.kid)
            .field("issuer", &self.issuer)
            .finish_non_exhaustive()
    }
}

impl AssertionSigner {
    pub fn from_settings(
        settings: &AssertionSettings,
        web_app_url: Option<&str>,
        access_token_secret: &[u8],
    ) -> Option<Self> {
        let issuer = settings.issuer.as_deref().or(web_app_url)?;
        let seed = derive_seed(
            settings
                .signing_key
                .as_deref()
                .unwrap_or(access_token_secret),
        );
        Some(Self::new(
            SigningKey::from_bytes(&seed),
            issuer.trim_end_matches('/').to_string(),
            settings.audience_prefixes.clone(),
        ))
    }

    fn new(key: SigningKey, issuer: String, audience_prefixes: Vec<String>) -> Self {
        let kid = key_id(&key);
        Self {
            key,
            kid,
            issuer,
            audience_prefixes,
        }
    }

    pub fn issuer(&self) -> &str {
        &self.issuer
    }

    pub fn check_audience(&self, audience: &str) -> Result<(), AudienceError> {
        if audience.is_empty() {
            return Err(AudienceError::Empty);
        }
        if audience.len() > MAX_AUDIENCE_LEN {
            return Err(AudienceError::TooLong);
        }
        if !audience
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || "._:/-".contains(c))
        {
            return Err(AudienceError::BadCharacters);
        }
        if !self
            .audience_prefixes
            .iter()
            .any(|prefix| audience.starts_with(prefix.as_str()) && audience.len() > prefix.len())
        {
            return Err(AudienceError::NotAllowed);
        }
        Ok(())
    }

    pub fn issue(
        &self,
        subject: &Subject,
        audience: &str,
        ttl_seconds: u32,
    ) -> Result<Issued, AudienceError> {
        self.issue_at(subject, audience, clamp_ttl(ttl_seconds), now_unix())
    }

    fn issue_at(
        &self,
        subject: &Subject,
        audience: &str,
        ttl: Duration,
        now: u64,
    ) -> Result<Issued, AudienceError> {
        self.check_audience(audience)?;
        let jti = uuid::Uuid::new_v4().to_string();
        let expires_at = now + ttl.as_secs();
        let header = serde_json::json!({ "alg": "EdDSA", "typ": "JWT", "kid": self.kid });
        let mut claims = serde_json::json!({
            "iss": self.issuer,
            "sub": subject.id.to_string(),
            "aud": audience,
            "iat": now,
            "nbf": now,
            "exp": expires_at,
            "jti": jti,
            "actor_type": subject.actor_type,
            "preferred_username": subject.username,
            "orgs": subject.organisations,
        });
        if let Some(email) = &subject.email {
            claims["email"] = serde_json::json!(email);
        }
        let signing_input = format!("{}.{}", encode_json(&header), encode_json(&claims));
        let signature = self.key.sign(signing_input.as_bytes());
        Ok(Issued {
            token: format!(
                "{signing_input}.{}",
                URL_SAFE_NO_PAD.encode(signature.to_bytes())
            ),
            jti,
            expires_at,
        })
    }

    pub fn jwks(&self) -> serde_json::Value {
        serde_json::json!({
            "keys": [{
                "kty": "OKP",
                "crv": "Ed25519",
                "alg": "EdDSA",
                "use": "sig",
                "kid": self.kid,
                "x": URL_SAFE_NO_PAD.encode(self.key.verifying_key().as_bytes()),
            }]
        })
    }
}

pub trait AssertionSignerState {
    fn assertion_signer(&self) -> Option<AssertionSigner>;
}

impl AssertionSignerState for crate::State {
    fn assertion_signer(&self) -> Option<AssertionSigner> {
        AssertionSigner::from_settings(
            &self.config.assertions,
            self.config.web_app_url.as_deref(),
            &self.config.access_token_secret_key,
        )
    }
}

pub fn grants_assertions(permissions: &[String]) -> bool {
    permissions.iter().any(|p| p == APP_PERMISSION)
}

pub fn is_valid_audience_prefix(prefix: &str) -> bool {
    prefix.len() > 1 && prefix.ends_with(['.', ':', '/'])
}

pub fn clamp_ttl(ttl_seconds: u32) -> Duration {
    match ttl_seconds {
        0 => DEFAULT_TTL,
        secs => Duration::from_secs(secs.into()).clamp(MIN_TTL, MAX_TTL),
    }
}

pub fn empty_jwks() -> serde_json::Value {
    serde_json::json!({ "keys": [] })
}

fn derive_seed(secret: &[u8]) -> [u8; 32] {
    let mut mac = Hmac::<Sha256>::new_from_slice(secret).expect("hmac accepts any key length");
    mac.update(KEY_LABEL);
    mac.finalize().into_bytes().into()
}

fn key_id(key: &SigningKey) -> String {
    let digest = Sha256::digest(key.verifying_key().as_bytes());
    URL_SAFE_NO_PAD.encode(digest)[..16].to_string()
}

fn encode_json(value: &serde_json::Value) -> String {
    URL_SAFE_NO_PAD.encode(serde_json::to_vec(value).expect("json values serialise"))
}

fn now_unix() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use ed25519_dalek::{Signature, Verifier, VerifyingKey};

    use super::*;

    fn signer() -> AssertionSigner {
        AssertionSigner::from_settings(
            &AssertionSettings::default(),
            Some("https://forest.example/"),
            b"test-access-token-secret-key-32b",
        )
        .expect("an issuer is configured")
    }

    fn subject() -> Subject {
        Subject {
            id: uuid::Uuid::nil(),
            actor_type: "user",
            username: "ada".into(),
            email: Some("ada@example.com".into()),
            organisations: vec!["understory".into()],
        }
    }

    fn decode(part: &str) -> serde_json::Value {
        serde_json::from_slice(&URL_SAFE_NO_PAD.decode(part).unwrap()).unwrap()
    }

    fn verify_with_jwks(token: &str, jwks: &serde_json::Value) -> bool {
        let x = jwks["keys"][0]["x"].as_str().unwrap();
        let key_bytes: [u8; 32] = URL_SAFE_NO_PAD.decode(x).unwrap().try_into().unwrap();
        let key = VerifyingKey::from_bytes(&key_bytes).unwrap();
        let (input, sig) = token.rsplit_once('.').unwrap();
        let sig: [u8; 64] = URL_SAFE_NO_PAD.decode(sig).unwrap().try_into().unwrap();
        key.verify(input.as_bytes(), &Signature::from_bytes(&sig))
            .is_ok()
    }

    #[test]
    fn an_issued_assertion_verifies_against_the_published_key() {
        let signer = signer();
        let issued = signer
            .issue_at(&subject(), "canopy-ops.connect.ops", DEFAULT_TTL, 1_000)
            .unwrap();
        assert!(verify_with_jwks(&issued.token, &signer.jwks()));
    }

    #[test]
    fn the_claims_name_the_user_the_audience_and_a_short_expiry() {
        let issued = signer()
            .issue_at(&subject(), "canopy-ops.connect.ops", DEFAULT_TTL, 1_000)
            .unwrap();
        let mut parts = issued.token.split('.');
        let header = decode(parts.next().unwrap());
        let claims = decode(parts.next().unwrap());

        assert_eq!(header["alg"], "EdDSA");
        assert_eq!(header["kid"], signer().jwks()["keys"][0]["kid"]);
        assert_eq!(claims["iss"], "https://forest.example");
        assert_eq!(claims["sub"], uuid::Uuid::nil().to_string());
        assert_eq!(claims["aud"], "canopy-ops.connect.ops");
        assert_eq!(claims["exp"], 1_120);
        assert_eq!(claims["jti"], issued.jti);
        assert_eq!(claims["orgs"], serde_json::json!(["understory"]));
        assert_eq!(claims["preferred_username"], "ada");
        assert_eq!(issued.expires_at, 1_120);
    }

    #[test]
    fn a_token_signed_by_another_secret_does_not_verify() {
        let other = AssertionSigner::from_settings(
            &AssertionSettings::default(),
            Some("https://forest.example"),
            b"another-access-token-secret-32b!",
        )
        .unwrap();
        let issued = other
            .issue_at(&subject(), "canopy-ops.connect.ops", DEFAULT_TTL, 1_000)
            .unwrap();
        assert!(!verify_with_jwks(&issued.token, &signer().jwks()));
    }

    #[test]
    fn a_dedicated_key_replaces_the_derived_one() {
        let dedicated = AssertionSigner::from_settings(
            &AssertionSettings {
                signing_key: Some(b"a-dedicated-assertion-signing-ky".to_vec()),
                ..AssertionSettings::default()
            },
            Some("https://forest.example"),
            b"test-access-token-secret-key-32b",
        )
        .unwrap();
        assert_ne!(dedicated.jwks(), signer().jwks());
    }

    #[test]
    fn the_jwks_holds_only_the_public_key() {
        let jwks = signer().jwks();
        let key = &jwks["keys"][0];
        assert_eq!(key["kty"], "OKP");
        assert_eq!(key["crv"], "Ed25519");
        assert!(key.get("d").is_none());
    }

    #[test]
    fn no_issuer_means_no_signer() {
        assert!(
            AssertionSigner::from_settings(&AssertionSettings::default(), None, b"secret")
                .is_none()
        );
    }

    #[test]
    fn audiences_outside_the_allowed_prefixes_are_refused() {
        let signer = signer();
        for (audience, expected) in [
            ("", AudienceError::Empty),
            ("canopy-ops.", AudienceError::NotAllowed),
            ("forest", AudienceError::NotAllowed),
            ("https://evil.example", AudienceError::NotAllowed),
            ("canopy-ops.connect ops", AudienceError::BadCharacters),
        ] {
            assert_eq!(
                signer
                    .issue_at(&subject(), audience, DEFAULT_TTL, 1)
                    .unwrap_err(),
                expected,
                "{audience:?}"
            );
        }
        let long = format!("canopy-ops.{}", "a".repeat(MAX_AUDIENCE_LEN));
        assert_eq!(
            signer.check_audience(&long).unwrap_err(),
            AudienceError::TooLong
        );
    }

    #[test]
    fn an_assertion_without_a_verified_email_carries_no_email_claim() {
        let issued = signer()
            .issue_at(
                &Subject {
                    email: None,
                    ..subject()
                },
                "canopy-ops.connect.ops",
                DEFAULT_TTL,
                1,
            )
            .unwrap();
        let claims = decode(issued.token.split('.').nth(1).unwrap());
        assert!(claims.get("email").is_none());
    }

    #[test]
    fn a_prefix_must_end_at_a_separator() {
        assert!(is_valid_audience_prefix("canopy-ops."));
        assert!(is_valid_audience_prefix("urn:ops:"));
        assert!(!is_valid_audience_prefix("canopy"));
        assert!(!is_valid_audience_prefix("."));
    }

    #[test]
    fn the_settings_never_print_the_signing_key() {
        let settings = AssertionSettings {
            signing_key: Some(b"super-secret-signing-key-bytes!!".to_vec()),
            ..AssertionSettings::default()
        };
        assert!(!format!("{settings:?}").contains("115"));
        assert!(!format!("{settings:?}").contains("super-secret"));
    }

    #[test]
    fn the_lifetime_is_clamped() {
        assert_eq!(clamp_ttl(0), DEFAULT_TTL);
        assert_eq!(clamp_ttl(1), MIN_TTL);
        assert_eq!(clamp_ttl(90), Duration::from_secs(90));
        assert_eq!(clamp_ttl(86_400), MAX_TTL);
    }
}
