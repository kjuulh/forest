use std::{
    convert::Infallible,
    fmt,
    pin::Pin,
    sync::{LazyLock, Mutex},
    task::{Context, Poll, ready},
    time::Duration,
};

use async_trait::async_trait;
use aws_sdk_kms::{
    Client,
    config::{
        Builder, ConfigBag, Intercept, RuntimeComponents,
        interceptors::{
            BeforeDeserializationInterceptorContextMut, BeforeTransmitInterceptorContextMut,
        },
        retry::RetryConfig,
        timeout::TimeoutConfig,
    },
    primitives::Blob,
    types::EncryptionAlgorithmSpec,
};
use aws_smithy_types::body::SdkBody;
use base64::{Engine, engine::general_purpose::STANDARD};
use bytes::Bytes;
use http_body::{Body, Frame, SizeHint};
use tracing::{Dispatch, instrument::WithSubscriber, subscriber::NoSubscriber};
use zeroize::{Zeroize, Zeroizing};

use crate::{Kms, KmsContext, KmsDecrypted, KmsEncrypted, KmsError};

type BoxError = Box<dyn std::error::Error + Send + Sync>;

const KMS_TIMEOUT: Duration = Duration::from_secs(5);
const ENCODED_DEK: usize = 44;
const MAX_RESPONSE: usize = 64 * 1024;
// The SDK serializes this all-zero stand-in, so the real DEK is only ever
// encoded into a buffer the adapter owns and wipes.
const STAND_IN: [u8; 32] = [0; 32];
const STAND_IN_FIELD: &[u8] = b"\"Plaintext\":\"AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA=\"";
const FIELD_PREFIX: usize = b"\"Plaintext\":\"".len();

// Key-bearing bodies are opaque to Smithy's message tracing. Silencing SDK
// polls as well covers what that cannot: LOG_SENSITIVE_BODIES=true prints the
// buffered Decrypt response, LOG_SIGNABLE_BODY=true prints the signed Encrypt
// body, and service error text is traced verbatim.
static KMS_DISPATCH: LazyLock<Dispatch> = LazyLock::new(|| Dispatch::new(NoSubscriber::default()));

/// The supplied client selects credentials and region. Budgets for concurrent
/// AWS calls belong to the caller, which can share a budget across scopes.
pub struct AwsKms {
    client: Client,
}

impl AwsKms {
    pub fn new(client: Client) -> Self {
        Self { client }
    }

    async fn send_encrypt(
        &self,
        arn: &str,
        context: &KmsContext<'_>,
        dek: &[u8; 32],
    ) -> Result<KmsEncrypted, KmsError> {
        let output = self
            .client
            .encrypt()
            .key_id(arn)
            .encryption_algorithm(EncryptionAlgorithmSpec::SymmetricDefault)
            .set_encryption_context(Some(context_map(context)))
            .plaintext(Blob::new(STAND_IN))
            .customize()
            .config_override(bounds())
            .interceptor(SubstitutePlaintext::new(dek))
            .send()
            .await
            .map_err(|_| KmsError)?;
        Ok(KmsEncrypted {
            key_arn: output.key_id.ok_or(KmsError)?,
            ciphertext: output.ciphertext_blob.ok_or(KmsError)?.into_inner(),
        })
    }

    async fn send_decrypt(
        &self,
        arn: &str,
        context: &KmsContext<'_>,
        ciphertext: &[u8],
    ) -> Result<KmsDecrypted, KmsError> {
        let output = self
            .client
            .decrypt()
            .key_id(arn)
            .encryption_algorithm(EncryptionAlgorithmSpec::SymmetricDefault)
            .set_encryption_context(Some(context_map(context)))
            .ciphertext_blob(Blob::new(ciphertext))
            .customize()
            .config_override(bounds())
            .interceptor(BufferPlaintext)
            .send()
            .await
            .map_err(|_| KmsError)?;
        let plaintext = Zeroizing::new(output.plaintext.ok_or(KmsError)?.into_inner());
        let mut dek = Zeroizing::new([0; 32]);
        let plaintext: &[u8; 32] = plaintext.as_slice().try_into().map_err(|_| KmsError)?;
        dek.copy_from_slice(plaintext);
        Ok(KmsDecrypted {
            key_arn: output.key_id.ok_or(KmsError)?,
            dek,
        })
    }
}

fn bounds() -> Builder {
    Builder::new()
        .retry_config(RetryConfig::disabled())
        .timeout_config(
            TimeoutConfig::builder()
                .operation_timeout(KMS_TIMEOUT)
                .build(),
        )
}

fn context_map(context: &KmsContext<'_>) -> std::collections::HashMap<String, String> {
    context
        .entries()
        .into_iter()
        .map(|(key, value)| (key.to_owned(), value.to_owned()))
        .collect()
}

#[async_trait]
impl Kms for AwsKms {
    async fn encrypt(
        &self,
        arn: &str,
        context: &KmsContext<'_>,
        dek: &[u8; 32],
    ) -> Result<KmsEncrypted, KmsError> {
        self.send_encrypt(arn, context, dek)
            .with_subscriber(KMS_DISPATCH.clone())
            .await
    }

    async fn decrypt(
        &self,
        arn: &str,
        context: &KmsContext<'_>,
        ciphertext: &[u8],
    ) -> Result<KmsDecrypted, KmsError> {
        self.send_decrypt(arn, context, ciphertext)
            .with_subscriber(KMS_DISPATCH.clone())
            .await
    }
}

struct SecretBuffer(Zeroizing<Vec<u8>>);

impl SecretBuffer {
    fn new(bytes: Zeroizing<Vec<u8>>) -> Self {
        #[cfg(test)]
        tests::LIVE_SECRETS.with(|live| live.set(live.get() + 1));
        Self(bytes)
    }

    fn into_bytes(self) -> Bytes {
        Bytes::from_owner(self)
    }
}

impl AsRef<[u8]> for SecretBuffer {
    fn as_ref(&self) -> &[u8] {
        &self.0
    }
}

#[cfg(test)]
impl Drop for SecretBuffer {
    fn drop(&mut self) {
        tests::LIVE_SECRETS.with(|live| live.set(live.get() - 1));
    }
}

/// Smithy's traces format an in-memory `SdkBody` with its bytes.
struct OpaqueBody(Option<Bytes>);

impl Body for OpaqueBody {
    type Data = Bytes;
    type Error = Infallible;

    fn poll_frame(
        mut self: Pin<&mut Self>,
        _: &mut Context<'_>,
    ) -> Poll<Option<Result<Frame<Bytes>, Infallible>>> {
        Poll::Ready(self.0.take().map(|bytes| Ok(Frame::data(bytes))))
    }

    fn is_end_stream(&self) -> bool {
        self.0.is_none()
    }

    fn size_hint(&self) -> SizeHint {
        SizeHint::with_exact(self.0.as_ref().map_or(0, |bytes| bytes.len() as u64))
    }
}

struct SubstitutePlaintext {
    encoded: Zeroizing<[u8; ENCODED_DEK]>,
    signed: Mutex<Option<Bytes>>,
}

impl SubstitutePlaintext {
    fn new(dek: &[u8; 32]) -> Self {
        let mut encoded = Zeroizing::new([0; ENCODED_DEK]);
        let written = STANDARD
            .encode_slice(dek, encoded.as_mut_slice())
            .expect("32 bytes encode to 44 base64 bytes");
        debug_assert_eq!(written, ENCODED_DEK);
        Self {
            encoded,
            signed: Mutex::new(None),
        }
    }
}

impl fmt::Debug for SubstitutePlaintext {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("SubstitutePlaintext")
    }
}

impl Intercept for SubstitutePlaintext {
    fn name(&self) -> &'static str {
        "ForestSubstitutePlaintext"
    }

    fn modify_before_signing(
        &self,
        context: &mut BeforeTransmitInterceptorContextMut<'_>,
        _: &RuntimeComponents,
        _: &mut ConfigBag,
    ) -> Result<(), BoxError> {
        let body = context
            .request()
            .body()
            .bytes()
            .ok_or("serialized Encrypt request is not buffered")?;
        let mut found = body
            .windows(STAND_IN_FIELD.len())
            .enumerate()
            .filter(|(_, window)| *window == STAND_IN_FIELD)
            .map(|(at, _)| at);
        let (Some(at), None) = (found.next(), found.next()) else {
            return Err("serialized Encrypt request lacks exactly one stand-in".into());
        };
        let start = at + FIELD_PREFIX;
        let mut replaced = Zeroizing::new(Vec::with_capacity(body.len()));
        replaced.extend_from_slice(&body[..start]);
        replaced.extend_from_slice(self.encoded.as_slice());
        replaced.extend_from_slice(&body[start + ENCODED_DEK..]);
        let replaced = SecretBuffer::new(replaced).into_bytes();
        *self.signed.lock().map_err(|_| "poisoned")? = Some(replaced.clone());
        *context.request_mut().body_mut() = SdkBody::from(replaced);
        Ok(())
    }

    fn modify_before_transmit(
        &self,
        context: &mut BeforeTransmitInterceptorContextMut<'_>,
        _: &RuntimeComponents,
        _: &mut ConfigBag,
    ) -> Result<(), BoxError> {
        let signed = self
            .signed
            .lock()
            .map_err(|_| "poisoned")?
            .take()
            .ok_or("Encrypt request was not signed with the plaintext")?;
        *context.request_mut().body_mut() = SdkBody::from_body_1_x(OpaqueBody(Some(signed)));
        Ok(())
    }
}

#[derive(Debug)]
struct BufferPlaintext;

impl Intercept for BufferPlaintext {
    fn name(&self) -> &'static str {
        "ForestBufferPlaintext"
    }

    fn modify_before_deserialization(
        &self,
        context: &mut BeforeDeserializationInterceptorContextMut<'_>,
        _: &RuntimeComponents,
        _: &mut ConfigBag,
    ) -> Result<(), BoxError> {
        let response = context.response_mut();
        let inner = response.take_body();
        *response.body_mut() = SdkBody::from_body_1_x(Collect {
            inner,
            buffer: None,
        });
        Ok(())
    }
}

/// Yields the Decrypt response as one adapter-owned frame, which Smithy's
/// buffering reuses instead of copying the key into memory nobody wipes. It
/// grows into fresh buffers because a `Vec` reallocation leaves the old copy.
struct Collect {
    inner: SdkBody,
    buffer: Option<SecretBuffer>,
}

impl Collect {
    fn append(&mut self, chunk: &[u8]) -> Result<(), BoxError> {
        if chunk.is_empty() {
            return Ok(());
        }
        let held: &[u8] = self.buffer.as_ref().map_or(&[], |buffer| &buffer.0);
        let needed = held.len() + chunk.len();
        if needed > MAX_RESPONSE {
            return Err("KMS response exceeds its bound".into());
        }
        let room = self.buffer.as_ref().map_or(0, |buffer| buffer.0.capacity());
        if needed > room {
            let mut grown = Zeroizing::new(Vec::with_capacity(needed.max(1024)));
            grown.extend_from_slice(held);
            self.buffer = Some(SecretBuffer::new(grown));
        }
        if let Some(buffer) = &mut self.buffer {
            buffer.0.extend_from_slice(chunk);
        }
        Ok(())
    }
}

impl Body for Collect {
    type Data = Bytes;
    type Error = BoxError;

    fn poll_frame(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
    ) -> Poll<Option<Result<Frame<Bytes>, BoxError>>> {
        let this = &mut *self;
        loop {
            match ready!(Pin::new(&mut this.inner).poll_frame(cx)) {
                Some(Ok(frame)) => {
                    let Ok(chunk) = frame.into_data() else {
                        continue;
                    };
                    let appended = this.append(&chunk);
                    if let Ok(mut owned) = chunk.try_into_mut() {
                        owned.as_mut().zeroize();
                    }
                    appended?;
                }
                Some(Err(error)) => return Poll::Ready(Some(Err(error))),
                None => {
                    let frame = this
                        .buffer
                        .take()
                        .map(|buffer| Ok(Frame::data(buffer.into_bytes())));
                    return Poll::Ready(frame);
                }
            }
        }
    }
}

#[cfg(test)]
#[path = "aws_tests.rs"]
mod tests;
