use std::sync::Arc;

use aes_gcm::aead::{Aead, OsRng, Payload, rand_core::RngCore};
use aes_gcm::{Aes256Gcm, KeyInit, Nonce};
use sha2::Digest;
use zeroize::Zeroizing;

const KMS_MAGIC: &[u8; 4] = b"fik1";
const LOCAL_MAGIC: &[u8; 4] = b"fil1";
const NONCE_LEN: usize = 12;
const FINGERPRINT_LEN: usize = 8;
pub const MIN_LOCAL_KEY_LEN: usize = 32;

pub type DataKey = Zeroizing<[u8; 32]>;

#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum ConfigCryptoError {
    #[error("INTEGRATION_CONFIG_KEY must be at least {MIN_LOCAL_KEY_LEN} bytes")]
    KeyTooShort,
    #[error("integration config could not be sealed: {0}")]
    Seal(String),
    #[error("integration config failed authentication: it was altered, moved, or sealed with another key")]
    Open,
    #[error("integration config was sealed with {0}, which this Forage is not configured with")]
    MissingKey(&'static str),
}

/// Where a row's data key belongs. Sent to KMS as the encryption context, so
/// the key policy can insist on it and CloudTrail records it.
pub struct RowContext<'a> {
    pub organisation: &'a str,
    pub integration: &'a str,
}

/// Wraps per-row data keys. The production implementation is AWS KMS; tests
/// use an in-memory one with the same binding.
#[async_trait::async_trait]
pub trait DataKeyWrapper: Send + Sync {
    /// Returns the key reference to store with the row, and the wrapped key.
    async fn wrap(&self, key: &DataKey, row: &RowContext<'_>) -> Result<(String, Vec<u8>), String>;
    async fn unwrap(
        &self,
        key_ref: &str,
        wrapped: &[u8],
        row: &RowContext<'_>,
    ) -> Result<DataKey, String>;
}

pub struct KmsWrapper {
    key_id: String,
    client: tokio::sync::OnceCell<aws_sdk_kms::Client>,
}

impl KmsWrapper {
    pub fn new(key_id: String) -> Self {
        Self {
            key_id,
            client: tokio::sync::OnceCell::new(),
        }
    }

    async fn client(&self) -> &aws_sdk_kms::Client {
        self.client
            .get_or_init(|| async {
                aws_sdk_kms::Client::new(&aws_config::load_defaults(aws_config::BehaviorVersion::latest()).await)
            })
            .await
    }

    /// Exactly these two keys: the key policy rejects any other context.
    fn context(row: &RowContext<'_>) -> std::collections::HashMap<String, String> {
        std::collections::HashMap::from([
            ("forage:organisation".to_string(), row.organisation.to_string()),
            ("forage:integration".to_string(), row.integration.to_string()),
        ])
    }
}

#[async_trait::async_trait]
impl DataKeyWrapper for KmsWrapper {
    async fn wrap(&self, key: &DataKey, row: &RowContext<'_>) -> Result<(String, Vec<u8>), String> {
        let out = self
            .client()
            .await
            .encrypt()
            .key_id(&self.key_id)
            .plaintext(aws_sdk_kms::primitives::Blob::new(key.to_vec()))
            .set_encryption_context(Some(Self::context(row)))
            .send()
            .await
            .map_err(|e| format!("KMS encrypt: {}", aws_sdk_kms::error::DisplayErrorContext(e)))?;
        let wrapped = out.ciphertext_blob().ok_or("KMS returned no ciphertext")?.as_ref().to_vec();
        Ok((out.key_id().unwrap_or(&self.key_id).to_string(), wrapped))
    }

    async fn unwrap(
        &self,
        key_ref: &str,
        wrapped: &[u8],
        row: &RowContext<'_>,
    ) -> Result<DataKey, String> {
        let out = self
            .client()
            .await
            .decrypt()
            .key_id(key_ref)
            .ciphertext_blob(aws_sdk_kms::primitives::Blob::new(wrapped.to_vec()))
            .set_encryption_context(Some(Self::context(row)))
            .send()
            .await
            .map_err(|e| format!("KMS decrypt: {}", aws_sdk_kms::error::DisplayErrorContext(e)))?;
        let plaintext = Zeroizing::new(out.plaintext().ok_or("KMS returned no plaintext")?.as_ref().to_vec());
        to_data_key(&plaintext).ok_or_else(|| "KMS returned a data key of the wrong length".to_string())
    }
}

fn to_data_key(bytes: &[u8]) -> Option<DataKey> {
    let mut key = Zeroizing::new([0u8; 32]);
    (bytes.len() == 32).then(|| {
        key.copy_from_slice(bytes);
        key
    })
}

/// A local key for servers without KMS, from INTEGRATION_CONFIG_KEY. It must
/// be independent of INTEGRATION_ENCRYPTION_KEY, which the old XOR rows
/// expose to anyone holding one of them.
pub struct LocalKey {
    key: DataKey,
    fingerprint: [u8; FINGERPRINT_LEN],
}

impl LocalKey {
    /// Accepts base64 of at least 32 bytes, or at least 32 raw bytes.
    pub fn from_config(value: &[u8]) -> Result<Self, ConfigCryptoError> {
        use base64::Engine;
        let decoded = std::str::from_utf8(value)
            .ok()
            .and_then(|s| base64::engine::general_purpose::STANDARD.decode(s.trim()).ok())
            .filter(|d| d.len() >= MIN_LOCAL_KEY_LEN)
            .map(Zeroizing::new);
        let material: &[u8] = match &decoded {
            Some(d) => d,
            None if value.len() >= MIN_LOCAL_KEY_LEN => value,
            None => return Err(ConfigCryptoError::KeyTooShort),
        };
        let mut key = Zeroizing::new([0u8; 32]);
        hkdf::Hkdf::<sha2::Sha256>::new(Some(b"forage/integration-config/local"), material)
            .expand(b"aes-256-gcm/v1", key.as_mut())
            .map_err(|_| ConfigCryptoError::KeyTooShort)?;
        let digest = sha2::Sha256::digest(key.as_ref());
        let mut fingerprint = [0u8; FINGERPRINT_LEN];
        fingerprint.copy_from_slice(&digest[..FINGERPRINT_LEN]);
        Ok(Self { key, fingerprint })
    }
}

pub enum Sealer {
    Kms(Arc<dyn DataKeyWrapper>),
    Local(LocalKey),
}

/// Seals new configs with `sealer` and opens rows sealed by KMS, by the
/// local key, or by the retired XOR encoding while `legacy` is set.
pub struct IntegrationKeys {
    sealer: Sealer,
    local: Option<LocalKey>,
    legacy: Option<Zeroizing<Vec<u8>>>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StoredFormat {
    Kms,
    Local,
    Legacy,
}

impl IntegrationKeys {
    /// `local` lets a KMS-sealing server still open rows a local key sealed;
    /// `legacy` is INTEGRATION_ENCRYPTION_KEY, used only to read XOR rows.
    pub fn new(sealer: Sealer, local: Option<LocalKey>, legacy: Option<Zeroizing<Vec<u8>>>) -> Self {
        Self { sealer, local, legacy }
    }

    pub fn sealing_format(&self) -> StoredFormat {
        match self.sealer {
            Sealer::Kms(_) => StoredFormat::Kms,
            Sealer::Local(_) => StoredFormat::Local,
        }
    }

    pub fn format_of(stored: &[u8]) -> StoredFormat {
        if stored.starts_with(KMS_MAGIC) {
            StoredFormat::Kms
        } else if stored.starts_with(LOCAL_MAGIC) {
            StoredFormat::Local
        } else {
            StoredFormat::Legacy
        }
    }

    /// Binds the ciphertext to its row, so a config copied onto another
    /// integration or organisation fails to open.
    fn aad(row: &RowContext<'_>) -> Vec<u8> {
        let mut out = Vec::new();
        for field in [
            b"forage/integration-config/v1".as_slice(),
            row.organisation.as_bytes(),
            row.integration.as_bytes(),
        ] {
            out.extend_from_slice(&(field.len() as u32).to_be_bytes());
            out.extend_from_slice(field);
        }
        out
    }

    pub async fn seal(&self, row: &RowContext<'_>, plaintext: &[u8]) -> Result<Vec<u8>, ConfigCryptoError> {
        match &self.sealer {
            Sealer::Kms(wrapper) => {
                let mut data_key = Zeroizing::new([0u8; 32]);
                OsRng.fill_bytes(data_key.as_mut());
                let (key_ref, wrapped) = wrapper.wrap(&data_key, row).await.map_err(ConfigCryptoError::Seal)?;
                let body = aead_seal(&data_key, row, plaintext)?;
                let mut out = KMS_MAGIC.to_vec();
                push_framed(&mut out, key_ref.as_bytes())?;
                push_framed(&mut out, &wrapped)?;
                out.extend_from_slice(&body);
                Ok(out)
            }
            Sealer::Local(local) => {
                let body = aead_seal(&local.key, row, plaintext)?;
                let mut out = LOCAL_MAGIC.to_vec();
                out.extend_from_slice(&local.fingerprint);
                out.extend_from_slice(&body);
                Ok(out)
            }
        }
    }

    pub async fn open(&self, row: &RowContext<'_>, stored: &[u8]) -> Result<Zeroizing<Vec<u8>>, ConfigCryptoError> {
        match Self::format_of(stored) {
            StoredFormat::Kms => {
                let Sealer::Kms(wrapper) = &self.sealer else {
                    return Err(ConfigCryptoError::MissingKey("KMS"));
                };
                let rest = &stored[KMS_MAGIC.len()..];
                let (key_ref, rest) = take_framed(rest).ok_or(ConfigCryptoError::Open)?;
                let (wrapped, body) = take_framed(rest).ok_or(ConfigCryptoError::Open)?;
                let key_ref = std::str::from_utf8(key_ref).map_err(|_| ConfigCryptoError::Open)?;
                let data_key = wrapper
                    .unwrap(key_ref, wrapped, row)
                    .await
                    .map_err(|_| ConfigCryptoError::Open)?;
                aead_open(&data_key, row, body)
            }
            StoredFormat::Local => {
                let local = match (&self.sealer, &self.local) {
                    (Sealer::Local(local), _) | (_, Some(local)) => local,
                    _ => return Err(ConfigCryptoError::MissingKey("INTEGRATION_CONFIG_KEY")),
                };
                let rest = &stored[LOCAL_MAGIC.len()..];
                if rest.len() < FINGERPRINT_LEN || rest[..FINGERPRINT_LEN] != local.fingerprint {
                    return Err(ConfigCryptoError::Open);
                }
                aead_open(&local.key, row, &rest[FINGERPRINT_LEN..])
            }
            StoredFormat::Legacy => {
                let legacy = self
                    .legacy
                    .as_ref()
                    .ok_or(ConfigCryptoError::MissingKey("the legacy INTEGRATION_ENCRYPTION_KEY"))?;
                Ok(Zeroizing::new(xor(stored, legacy)))
            }
        }
    }
}

fn aead_seal(key: &DataKey, row: &RowContext<'_>, plaintext: &[u8]) -> Result<Vec<u8>, ConfigCryptoError> {
    let cipher = Aes256Gcm::new_from_slice(key.as_ref()).map_err(|e| ConfigCryptoError::Seal(e.to_string()))?;
    let mut nonce = [0u8; NONCE_LEN];
    OsRng.fill_bytes(&mut nonce);
    let aad = IntegrationKeys::aad(row);
    let ciphertext = cipher
        .encrypt(Nonce::from_slice(&nonce), Payload { msg: plaintext, aad: &aad })
        .map_err(|_| ConfigCryptoError::Seal("AES-GCM".into()))?;
    let mut out = nonce.to_vec();
    out.extend_from_slice(&ciphertext);
    Ok(out)
}

fn aead_open(key: &DataKey, row: &RowContext<'_>, body: &[u8]) -> Result<Zeroizing<Vec<u8>>, ConfigCryptoError> {
    if body.len() <= NONCE_LEN {
        return Err(ConfigCryptoError::Open);
    }
    let cipher = Aes256Gcm::new_from_slice(key.as_ref()).map_err(|_| ConfigCryptoError::Open)?;
    let (nonce, ciphertext) = body.split_at(NONCE_LEN);
    let aad = IntegrationKeys::aad(row);
    cipher
        .decrypt(Nonce::from_slice(nonce), Payload { msg: ciphertext, aad: &aad })
        .map(Zeroizing::new)
        .map_err(|_| ConfigCryptoError::Open)
}

fn push_framed(out: &mut Vec<u8>, field: &[u8]) -> Result<(), ConfigCryptoError> {
    let len = u16::try_from(field.len()).map_err(|_| ConfigCryptoError::Seal("field too long".into()))?;
    out.extend_from_slice(&len.to_be_bytes());
    out.extend_from_slice(field);
    Ok(())
}

fn take_framed(bytes: &[u8]) -> Option<(&[u8], &[u8])> {
    let len = u16::from_be_bytes(bytes.get(..2)?.try_into().ok()?) as usize;
    let field = bytes.get(2..2 + len)?;
    Some((field, &bytes[2 + len..]))
}

/// The encoding configs were stored with before AEAD. Kept only so the
/// legacy rows can be read and re-sealed; nothing is written this way.
pub fn xor(data: &[u8], key: &[u8]) -> Vec<u8> {
    if key.is_empty() {
        return data.to_vec();
    }
    data.iter()
        .enumerate()
        .map(|(i, b)| b ^ key[i % key.len()])
        .collect()
}

#[cfg(test)]
#[path = "config_crypto_tests.rs"]
mod tests;
