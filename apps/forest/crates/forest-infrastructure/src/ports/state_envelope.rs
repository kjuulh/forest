use std::{collections::HashMap, sync::Arc};

use bytes::Bytes;
use forest_domain::protected_terraform_state::BlobRef;
use forest_state_envelope::{
    self as codec, Binding, KekRing, Kms, KmsPolicy, KmsRead, ObjectIntegrity, OpenedPayload,
    Payload, RecordIdentity, ScopeId,
};
use uuid::Uuid;

#[derive(Debug, thiserror::Error)]
pub enum EnvelopeError {
    #[error("state envelope is unavailable")]
    Unavailable,
    #[error("state envelope failed integrity verification")]
    Integrity,
}

impl From<codec::Error> for EnvelopeError {
    fn from(error: codec::Error) -> Self {
        match error {
            codec::Error::KekUnavailable | codec::Error::Kms(_) | codec::Error::Randomness => {
                Self::Unavailable
            }
            _ => Self::Integrity,
        }
    }
}

pub struct ScopeKms {
    pub scope: ScopeId,
    pub current_arn: String,
    pub historical_arns: Vec<String>,
}

struct Providers {
    kms: Arc<dyn Kms>,
    ring: Arc<dyn KekRing>,
    scopes: HashMap<String, ScopeKms>,
}

#[async_trait::async_trait]
trait StateEnvelopePort: Send + Sync {
    async fn seal(&self, scope_id: &str, record: Uuid, body: &[u8])
    -> Result<Bytes, EnvelopeError>;
    async fn open(
        &self,
        scope_id: &str,
        record: Uuid,
        reference: &BlobRef,
        sealed: &[u8],
    ) -> Result<Bytes, EnvelopeError>;
}

#[derive(Clone)]
pub struct StateEnvelope(Arc<dyn StateEnvelopePort>);

impl Default for StateEnvelope {
    fn default() -> Self {
        Self(Arc::new(OffEnvelope))
    }
}

struct OffEnvelope;

#[async_trait::async_trait]
impl StateEnvelopePort for OffEnvelope {
    async fn seal(&self, _: &str, _: Uuid, _: &[u8]) -> Result<Bytes, EnvelopeError> {
        Err(EnvelopeError::Unavailable)
    }

    async fn open(&self, _: &str, _: Uuid, _: &BlobRef, _: &[u8]) -> Result<Bytes, EnvelopeError> {
        Err(EnvelopeError::Unavailable)
    }
}

impl StateEnvelope {
    pub fn new(
        kms: Arc<dyn Kms>,
        ring: Arc<dyn KekRing>,
        scopes: impl IntoIterator<Item = ScopeKms>,
    ) -> Self {
        let scopes = scopes
            .into_iter()
            .map(|keys| (keys.scope.as_str().to_owned(), keys))
            .collect();
        Self(Arc::new(Providers { kms, ring, scopes }))
    }

    pub async fn seal(
        &self,
        scope_id: &str,
        record: Uuid,
        body: &[u8],
    ) -> Result<Bytes, EnvelopeError> {
        self.0.seal(scope_id, record, body).await
    }

    pub async fn open(
        &self,
        scope_id: &str,
        record: Uuid,
        reference: &BlobRef,
        sealed: &[u8],
    ) -> Result<Bytes, EnvelopeError> {
        self.0.open(scope_id, record, reference, sealed).await
    }
}

#[async_trait::async_trait]
impl StateEnvelopePort for Providers {
    async fn seal(
        &self,
        scope_id: &str,
        record: Uuid,
        body: &[u8],
    ) -> Result<Bytes, EnvelopeError> {
        let keys = self
            .scopes
            .get(scope_id)
            .ok_or(EnvelopeError::Unavailable)?;
        let policy = KmsPolicy {
            current_arn: &keys.current_arn,
            historical_arns: &[],
        };
        let binding = Binding {
            scope: &keys.scope,
            record: RecordIdentity::State { record },
        };
        let sealed = codec::seal(
            self.kms.as_ref(),
            self.ring.as_ref(),
            policy,
            binding,
            Payload::State(body),
        )
        .await?;
        Ok(Bytes::from(sealed.bytes))
    }

    async fn open(
        &self,
        scope_id: &str,
        record: Uuid,
        reference: &BlobRef,
        sealed: &[u8],
    ) -> Result<Bytes, EnvelopeError> {
        let keys = self
            .scopes
            .get(scope_id)
            .ok_or(EnvelopeError::Unavailable)?;
        let historical_arns: Vec<_> = keys.historical_arns.iter().map(String::as_str).collect();
        let read = KmsRead::Scoped(KmsPolicy {
            current_arn: &keys.current_arn,
            historical_arns: &historical_arns,
        });
        let binding = Binding {
            scope: &keys.scope,
            record: RecordIdentity::State { record },
        };
        let expected = ObjectIntegrity {
            ciphertext_bytes: reference.ciphertext_bytes,
            ciphertext_sha256: reference.ciphertext_sha256,
        };
        let opened = codec::open(
            self.kms.as_ref(),
            self.ring.as_ref(),
            read,
            binding,
            sealed,
            expected,
        )
        .await?;
        Ok(Bytes::from_owner(Plaintext(opened)))
    }
}

struct Plaintext(OpenedPayload);

impl AsRef<[u8]> for Plaintext {
    fn as_ref(&self) -> &[u8] {
        let Payload::State(bytes) = self.0.payload() else {
            unreachable!("opened with a state record identity")
        };
        bytes
    }
}
