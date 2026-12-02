use std::collections::HashMap;

use aes_gcm::aead::{OsRng, rand_core::RngCore};
use aes_gcm::{
    Aes256Gcm, KeyInit, Nonce,
    aead::{Aead, Payload},
};
use anyhow::Context;
use sha2::Digest;
use tokio::sync::OnceCell;
use zeroize::Zeroizing;

use super::crypto::{DATA_KEY_LEN, DataKey};

#[derive(Clone)]
pub enum KeyConfig {
    Kms { key_id: String },
    Local { master_key: Zeroizing<Vec<u8>> },
}

pub struct WrappedKey {
    pub provider: &'static str,
    pub key_ref: String,
    pub wrapped: Vec<u8>,
}

/// Wraps each secret's data key. The wrapped form is bound to the secret's
/// organisation and name, so it cannot be unwrapped for another secret.
pub struct KeyWrapper {
    config: KeyConfig,
    kms: OnceCell<aws_sdk_kms::Client>,
}

impl KeyWrapper {
    pub fn new(config: KeyConfig) -> Self {
        Self {
            config,
            kms: OnceCell::new(),
        }
    }

    pub async fn wrap(
        &self,
        data_key: &DataKey,
        organisation: &str,
        name: &str,
    ) -> anyhow::Result<WrappedKey> {
        match &self.config {
            KeyConfig::Local { master_key } => {
                let cipher = Aes256Gcm::new_from_slice(master_key).context("master key")?;
                let mut nonce = [0u8; 12];
                OsRng.fill_bytes(&mut nonce);
                let aad = super::crypto::data_key_aad(organisation, name);
                let mut wrapped = nonce.to_vec();
                wrapped.extend(
                    cipher
                        .encrypt(
                            Nonce::from_slice(&nonce),
                            Payload {
                                msg: data_key.as_ref(),
                                aad: &aad,
                            },
                        )
                        .map_err(|_| anyhow::anyhow!("wrap data key"))?,
                );
                Ok(WrappedKey {
                    provider: "local",
                    key_ref: local_fingerprint(master_key),
                    wrapped,
                })
            }
            KeyConfig::Kms { key_id } => {
                let out = self
                    .kms()
                    .await
                    .encrypt()
                    .key_id(key_id)
                    .plaintext(aws_sdk_kms::primitives::Blob::new(data_key.to_vec()))
                    .set_encryption_context(Some(encryption_context(organisation, name)))
                    .send()
                    .await
                    .context("KMS encrypt")?;
                Ok(WrappedKey {
                    provider: "kms",
                    key_ref: out.key_id().unwrap_or(key_id).to_string(),
                    wrapped: out
                        .ciphertext_blob()
                        .context("KMS returned no ciphertext")?
                        .as_ref()
                        .to_vec(),
                })
            }
        }
    }

    pub async fn unwrap(
        &self,
        provider: &str,
        key_ref: &str,
        wrapped: &[u8],
        organisation: &str,
        name: &str,
    ) -> anyhow::Result<DataKey> {
        let plaintext: Zeroizing<Vec<u8>> = match (&self.config, provider) {
            (KeyConfig::Local { master_key }, "local") => {
                anyhow::ensure!(
                    key_ref == local_fingerprint(master_key),
                    "secret was sealed with a different master key"
                );
                anyhow::ensure!(wrapped.len() > 12, "wrapped data key is truncated");
                let cipher = Aes256Gcm::new_from_slice(master_key).context("master key")?;
                let aad = super::crypto::data_key_aad(organisation, name);
                Zeroizing::new(
                    cipher
                        .decrypt(
                            Nonce::from_slice(&wrapped[..12]),
                            Payload {
                                msg: &wrapped[12..],
                                aad: &aad,
                            },
                        )
                        .map_err(|_| anyhow::anyhow!("data key failed authentication"))?,
                )
            }
            (KeyConfig::Kms { .. }, "kms") => {
                let out = self
                    .kms()
                    .await
                    .decrypt()
                    .key_id(key_ref)
                    .ciphertext_blob(aws_sdk_kms::primitives::Blob::new(wrapped.to_vec()))
                    .set_encryption_context(Some(encryption_context(organisation, name)))
                    .send()
                    .await
                    .context("KMS decrypt")?;
                Zeroizing::new(
                    out.plaintext()
                        .context("KMS returned no plaintext")?
                        .as_ref()
                        .to_vec(),
                )
            }
            (_, other) => {
                anyhow::bail!(
                    "secret was sealed by key provider '{other}', which is not configured"
                )
            }
        };

        anyhow::ensure!(
            plaintext.len() == DATA_KEY_LEN,
            "data key has the wrong length"
        );
        let mut key = Zeroizing::new([0u8; DATA_KEY_LEN]);
        key.copy_from_slice(&plaintext);
        Ok(key)
    }

    async fn kms(&self) -> &aws_sdk_kms::Client {
        self.kms
            .get_or_init(|| async {
                let config = aws_config::load_defaults(aws_config::BehaviorVersion::latest()).await;
                aws_sdk_kms::Client::new(&config)
            })
            .await
    }
}

fn encryption_context(organisation: &str, name: &str) -> HashMap<String, String> {
    HashMap::from([
        ("forest:organisation".to_string(), organisation.to_string()),
        ("forest:secret".to_string(), name.to_string()),
    ])
}

fn local_fingerprint(master_key: &[u8]) -> String {
    let digest =
        sha2::Sha256::digest([b"forest/org-secret-master/v1".as_slice(), master_key].concat());
    format!("local:{}", hex::encode(&digest[..8]))
}

#[cfg(test)]
#[path = "keys_tests.rs"]
mod tests;
