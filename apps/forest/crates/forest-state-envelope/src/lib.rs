//! Forest state envelope v2. Callers authorize the binding and verify the exact
//! object-store locator and version before passing a trusted digest and length.

use aes_gcm::{
    Aes256Gcm, KeyInit, Nonce, Tag,
    aead::{
        AeadInPlace, OsRng,
        rand_core::{CryptoRng, RngCore},
    },
};
use async_trait::async_trait;
use core::{mem::ManuallyDrop, ops::Deref};
use hkdf::Hkdf;
use sha2::Sha256;
use thiserror::Error;
use zeroize::{Zeroize, Zeroizing};

mod wire;
pub use wire::{
    Binding, MAX_OBJECT_BYTES, MAX_PAYLOAD_BYTES, OpenedPayload, Payload, Purpose, RecordIdentity,
    ScopeId,
};
use wire::{
    Body, MAX_ARN, MAX_KMS_BLOB, NONCE, Object, SALT, TAG, Wrap, digest, frame, sealed,
    validate_kek,
};

#[cfg(feature = "aws-kms")]
pub mod aws;

#[derive(Debug, Error, PartialEq, Eq)]
#[non_exhaustive]
pub enum Error {
    #[error("invalid envelope input")]
    InvalidInput,
    #[error("envelope exceeds codec size bounds")]
    TooLarge,
    #[error("envelope does not match the trusted object reference")]
    Integrity,
    #[error("malformed v2 envelope or plan payload")]
    Malformed,
    #[error("envelope does not match the trusted binding")]
    Binding,
    #[error("KMS key is not approved for this operation")]
    KmsKey,
    #[error("exact KEK generation is unavailable")]
    KekUnavailable,
    #[error("KMS operation failed")]
    Kms(#[from] KmsError),
    #[error("invalid KMS response")]
    KmsResponse,
    #[error("OS randomness unavailable")]
    Randomness,
    #[error("envelope authentication failed")]
    Authentication,
}

#[derive(Debug, Error, PartialEq, Eq)]
#[error("KMS provider operation failed")]
pub struct KmsError;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ObjectIntegrity {
    pub ciphertext_bytes: u64,
    pub ciphertext_sha256: [u8; 32],
}

pub struct SealedObject {
    pub bytes: Vec<u8>,
    pub integrity: ObjectIntegrity,
}

/// The independently authorized ARNs for one scope, never taken from an object.
#[derive(Debug, Clone, Copy)]
pub struct KmsPolicy<'a> {
    pub current_arn: &'a str,
    pub historical_arns: &'a [&'a str],
}

#[derive(Debug, Clone, Copy)]
pub enum KmsRead<'a> {
    Scoped(KmsPolicy<'a>),
    /// Offline recovery only, from the pinned original-to-replica mapping.
    RecoveryReplica {
        original_arn: &'a str,
        replica_arn: &'a str,
    },
}

impl<'a> KmsRead<'a> {
    fn resolve(self, stored: &'a str) -> Result<&'a str, Error> {
        validate_arn(stored)?;
        match self {
            Self::Scoped(policy)
                if stored == policy.current_arn || policy.historical_arns.contains(&stored) =>
            {
                Ok(stored)
            }
            Self::RecoveryReplica {
                original_arn,
                replica_arn,
            } if stored == original_arn => {
                validate_arn(replica_arn)?;
                Ok(replica_arn)
            }
            _ => Err(Error::KmsKey),
        }
    }
}

fn validate_arn(arn: &str) -> Result<(), Error> {
    if arn.len() > MAX_ARN {
        return Err(Error::TooLarge);
    }
    let [prefix, partition, service, region, account, resource] =
        arn_parts(arn).ok_or(Error::KmsKey)?;
    let valid = prefix == "arn"
        && service == "kms"
        && is_aws_label(partition)
        && is_aws_label(region)
        && is_account(account)
        && is_key_resource(resource);
    if valid { Ok(()) } else { Err(Error::KmsKey) }
}

fn arn_parts(arn: &str) -> Option<[&str; 6]> {
    let mut parts = arn.split(':');
    let mut fields = [""; 6];
    for field in &mut fields {
        *field = parts.next()?;
    }
    parts.next().is_none().then_some(fields)
}

fn is_aws_label(label: &str) -> bool {
    !label.is_empty()
        && label
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
}

fn is_account(account: &str) -> bool {
    account.len() == 12 && account.bytes().all(|b| b.is_ascii_digit())
}

fn is_key_resource(resource: &str) -> bool {
    resource
        .strip_prefix("key/")
        .is_some_and(|id| is_multi_region_key(id) || is_key_uuid(id))
}

fn is_multi_region_key(id: &str) -> bool {
    id.strip_prefix("mrk-")
        .is_some_and(|hex| hex.len() == 32 && hex.bytes().all(|b| b.is_ascii_hexdigit()))
}

fn is_key_uuid(id: &str) -> bool {
    id.len() == 36 && uuid::Uuid::try_parse(id).is_ok()
}

pub struct KmsContext<'a> {
    scope: &'a ScopeId,
    purpose: Purpose,
    record: String,
}

impl<'a> KmsContext<'a> {
    fn new(scope: &'a ScopeId, purpose: Purpose, identity: &[u8]) -> Self {
        Self {
            scope,
            purpose,
            record: hex::encode(digest(identity)),
        }
    }

    pub fn entries(&self) -> [(&'static str, &str); 4] {
        [
            ("forest:format", "2"),
            ("forest:scope", self.scope.as_str()),
            ("forest:purpose", self.purpose.as_str()),
            ("forest:record", &self.record),
        ]
    }
}

pub struct KmsEncrypted {
    pub key_arn: String,
    pub ciphertext: Vec<u8>,
}

pub struct KmsDecrypted {
    pub key_arn: String,
    pub dek: Zeroizing<[u8; 32]>,
}

/// A provider pins the request key and reports the actual response ARN, without
/// fallback. Providers own request deadlines and must not log raw KMS messages.
#[async_trait]
pub trait Kms: Send + Sync {
    async fn encrypt(
        &self,
        arn: &str,
        context: &KmsContext<'_>,
        dek: &[u8; 32],
    ) -> Result<KmsEncrypted, KmsError>;
    async fn decrypt(
        &self,
        arn: &str,
        context: &KmsContext<'_>,
        ciphertext: &[u8],
    ) -> Result<KmsDecrypted, KmsError>;
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct KekRef<'a> {
    pub id: &'a str,
    pub version: &'a str,
}

pub struct KekGeneration<'a> {
    pub reference: KekRef<'a>,
    pub key: &'a Zeroizing<[u8; 32]>,
}

/// An already loaded, trusted class ring. `readable` matches both fields exactly;
/// it never uses an object's identifiers to fetch a secret on demand.
pub trait KekRing: Send + Sync {
    fn current(&self) -> Option<KekGeneration<'_>>;
    fn readable(&self, reference: KekRef<'_>) -> Option<&Zeroizing<[u8; 32]>>;
}

fn active(ring: &dyn KekRing) -> Result<KekGeneration<'_>, Error> {
    let generation = ring.current().ok_or(Error::KekUnavailable)?;
    validate_kek(generation.reference)?;
    Ok(generation)
}

fn random<const N: usize>(rng: &mut impl RngCore) -> Result<[u8; N], Error> {
    let mut bytes = [0; N];
    rng.try_fill_bytes(&mut bytes)
        .map_err(|_| Error::Randomness)?;
    Ok(bytes)
}

fn wrap_aad(body_aad: &[u8], arn: &str, kek: KekRef<'_>) -> Vec<u8> {
    frame(&[
        b"forest/terraform-wrap",
        body_aad,
        arn.as_bytes(),
        kek.id.as_bytes(),
        kek.version.as_bytes(),
    ])
}

fn wrap_key(body: &Body<'_>, kek: &[u8; 32], salt: &[u8; SALT]) -> Zeroizing<[u8; 32]> {
    let mut key = Zeroizing::new([0; 32]);
    let (mut prk, hkdf) = Hkdf::<Sha256>::extract(Some(salt), kek);
    prk.as_mut_slice().zeroize();
    hkdf.expand(
        &frame(&[
            b"forest/terraform-kek/v2",
            body.scope.as_str().as_bytes(),
            body.identity,
        ]),
        key.as_mut(),
    )
    .expect("a 32-byte HKDF-SHA-256 output is in bounds");
    key
}

/// `Aes256Gcm` wipes its AES round keys, but where POLYVAL picks CLMUL or PMULL
/// at runtime it never drops the hash key and accumulator derived from the key.
struct Gcm(ManuallyDrop<Aes256Gcm>);

impl Gcm {
    fn new(key: &[u8; 32]) -> Self {
        Self(ManuallyDrop::new(Aes256Gcm::new(key.into())))
    }
}

impl Deref for Gcm {
    type Target = Aes256Gcm;

    fn deref(&self) -> &Aes256Gcm {
        &self.0
    }
}

impl Drop for Gcm {
    fn drop(&mut self) {
        // SAFETY: AES-GCM holds only fixed-size key schedules, field elements
        // and zero-sized CPU feature tokens, all valid as zeroes, and
        // `ManuallyDrop` keeps their own `Drop` impls off the wiped value.
        unsafe { zeroize::zeroize_flat_type::<Aes256Gcm>(&mut *self.0) }
    }
}

fn encrypt(key: &[u8; 32], nonce: &[u8; NONCE], aad: &[u8], data: &mut [u8]) -> Result<Tag, Error> {
    Gcm::new(key)
        .encrypt_in_place_detached(Nonce::from_slice(nonce), aad, data)
        .map_err(|_| Error::Authentication)
}

fn decrypt(
    key: &[u8; 32],
    nonce: &[u8; NONCE],
    aad: &[u8],
    ciphertext: &[u8],
) -> Result<Zeroizing<Vec<u8>>, Error> {
    let (ciphertext, tag) = ciphertext
        .split_last_chunk::<TAG>()
        .ok_or(Error::Malformed)?;
    let mut data = Zeroizing::new(ciphertext.to_vec());
    Gcm::new(key)
        .decrypt_in_place_detached(
            Nonce::from_slice(nonce),
            aad,
            &mut data,
            Tag::from_slice(tag),
        )
        .map_err(|_| Error::Authentication)?;
    Ok(data)
}

fn unwrap(
    ring: &dyn KekRing,
    object: &Object<'_>,
    body_aad: &[u8],
) -> Result<Zeroizing<Vec<u8>>, Error> {
    let wrap = &object.wrap;
    let kek = ring.readable(wrap.kek).ok_or(Error::KekUnavailable)?;
    let key = wrap_key(&object.body, kek, wrap.salt);
    decrypt(
        &key,
        wrap.nonce,
        &wrap_aad(body_aad, wrap.arn, wrap.kek),
        wrap.ciphertext,
    )
}

fn wrapped_header(
    rng: &mut impl RngCore,
    body: &Body<'_>,
    arn: &str,
    kek: KekGeneration<'_>,
    kms_blob: &[u8],
) -> Result<Vec<u8>, Error> {
    let salt = random(rng)?;
    let nonce = random(rng)?;
    let key = wrap_key(body, kek.key, &salt);
    let mut ciphertext = Vec::with_capacity(kms_blob.len() + TAG);
    ciphertext.extend_from_slice(kms_blob);
    let tag = encrypt(
        &key,
        &nonce,
        &wrap_aad(&body.aad(), arn, kek.reference),
        &mut ciphertext,
    )?;
    ciphertext.extend_from_slice(&tag);
    Ok(Wrap {
        arn,
        kek: kek.reference,
        salt: &salt,
        nonce: &nonce,
        ciphertext: &ciphertext,
    }
    .header(body))
}

async fn kms_encrypt(
    kms: &dyn Kms,
    arn: &str,
    context: &KmsContext<'_>,
    dek: &[u8; 32],
) -> Result<Vec<u8>, Error> {
    let out = kms.encrypt(arn, context, dek).await?;
    if out.key_arn != arn || out.ciphertext.is_empty() || out.ciphertext.len() > MAX_KMS_BLOB {
        return Err(Error::KmsResponse);
    }
    Ok(out.ciphertext)
}

async fn kms_decrypt(
    kms: &dyn Kms,
    arn: &str,
    context: &KmsContext<'_>,
    blob: &[u8],
) -> Result<Zeroizing<[u8; 32]>, Error> {
    let out = kms.decrypt(arn, context, blob).await?;
    if out.key_arn != arn {
        return Err(Error::KmsResponse);
    }
    Ok(out.dek)
}

pub async fn seal(
    kms: &dyn Kms,
    ring: &dyn KekRing,
    policy: KmsPolicy<'_>,
    binding: Binding<'_>,
    payload: Payload<'_>,
) -> Result<SealedObject, Error> {
    seal_with_rng(kms, ring, policy, binding, payload, &mut OsRng).await
}

async fn seal_with_rng(
    kms: &dyn Kms,
    ring: &dyn KekRing,
    policy: KmsPolicy<'_>,
    binding: Binding<'_>,
    payload: Payload<'_>,
    rng: &mut (impl RngCore + CryptoRng + Send),
) -> Result<SealedObject, Error> {
    let purpose = binding.record.purpose();
    if purpose != payload.purpose() {
        return Err(Error::Binding);
    }
    let arn = policy.current_arn;
    validate_arn(arn)?;
    let kek = active(ring)?;
    let identity = binding.record.encode()?;
    let mut bytes = payload.encode()?;
    let mut dek = Zeroizing::new([0; 32]);
    rng.try_fill_bytes(dek.as_mut())
        .map_err(|_| Error::Randomness)?;
    let nonce = random(rng)?;
    let body = Body {
        purpose,
        scope: binding.scope,
        identity: &identity,
        size: bytes.len(),
        nonce: &nonce,
    };
    let tag = encrypt(&dek, &nonce, &body.aad(), &mut bytes)?;
    bytes.extend_from_slice(&tag);
    let context = KmsContext::new(binding.scope, purpose, &identity);
    let kms_blob = kms_encrypt(kms, arn, &context, &dek).await?;
    drop(dek);
    let header = wrapped_header(rng, &body, arn, kek, &kms_blob)?;
    let body_len = bytes.len();
    bytes.resize(header.len() + body_len, 0);
    bytes.copy_within(..body_len, header.len());
    bytes[..header.len()].copy_from_slice(&header);
    Ok(sealed(std::mem::take(&mut *bytes)))
}

pub async fn open(
    kms: &dyn Kms,
    ring: &dyn KekRing,
    read: KmsRead<'_>,
    binding: Binding<'_>,
    bytes: &[u8],
    expected: ObjectIntegrity,
) -> Result<OpenedPayload, Error> {
    let identity = binding.record.encode()?;
    let object = Object::parse(bytes, expected, binding, &identity)?;
    let arn = read.resolve(object.wrap.arn)?;
    let aad = object.body.aad();
    let kms_blob = unwrap(ring, &object, &aad)?;
    let context = KmsContext::new(binding.scope, object.body.purpose, &identity);
    let dek = kms_decrypt(kms, arn, &context, &kms_blob).await?;
    let plaintext = decrypt(&dek, object.body.nonce, &aad, object.ciphertext)?;
    OpenedPayload::new(object.body.purpose, plaintext)
}

/// Rewrap without authority to access KMS or the DEK.
pub fn rewrap_kek(
    ring: &dyn KekRing,
    policy: KmsPolicy<'_>,
    binding: Binding<'_>,
    bytes: &[u8],
    expected: ObjectIntegrity,
) -> Result<SealedObject, Error> {
    let identity = binding.record.encode()?;
    let object = Object::parse(bytes, expected, binding, &identity)?;
    let arn = KmsRead::Scoped(policy).resolve(object.wrap.arn)?;
    let kek = active(ring)?;
    let kms_blob = unwrap(ring, &object, &object.body.aad())?;
    replace_wrap(&object, arn, kek, &kms_blob)
}

/// `policy.current_arn` is the replacement; the original must remain readable.
pub async fn rewrap_kms(
    kms: &dyn Kms,
    ring: &dyn KekRing,
    policy: KmsPolicy<'_>,
    binding: Binding<'_>,
    bytes: &[u8],
    expected: ObjectIntegrity,
) -> Result<SealedObject, Error> {
    let identity = binding.record.encode()?;
    let object = Object::parse(bytes, expected, binding, &identity)?;
    let arn = policy.current_arn;
    validate_arn(arn)?;
    if arn == object.wrap.arn || !policy.historical_arns.contains(&object.wrap.arn) {
        return Err(Error::KmsKey);
    }
    let old = KmsRead::Scoped(policy).resolve(object.wrap.arn)?;
    let kek = active(ring)?;
    let kms_blob = unwrap(ring, &object, &object.body.aad())?;
    let context = KmsContext::new(binding.scope, object.body.purpose, &identity);
    let dek = kms_decrypt(kms, old, &context, &kms_blob).await?;
    let kms_blob = kms_encrypt(kms, arn, &context, &dek).await?;
    drop(dek);
    replace_wrap(&object, arn, kek, &kms_blob)
}

fn replace_wrap(
    object: &Object<'_>,
    arn: &str,
    kek: KekGeneration<'_>,
    kms_blob: &[u8],
) -> Result<SealedObject, Error> {
    let header = wrapped_header(&mut OsRng, &object.body, arn, kek, kms_blob)?;
    let mut bytes = Vec::with_capacity(header.len() + object.ciphertext.len());
    bytes.extend_from_slice(&header);
    bytes.extend_from_slice(object.ciphertext);
    Ok(sealed(bytes))
}

#[cfg(test)]
mod tests;
