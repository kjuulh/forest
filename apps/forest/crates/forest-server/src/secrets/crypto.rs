use aes_gcm::aead::{OsRng, rand_core::RngCore};
use aes_gcm::{
    Aes256Gcm, KeyInit, Nonce,
    aead::{Aead, Payload},
};
use anyhow::Context;
use zeroize::Zeroizing;

pub const DATA_KEY_LEN: usize = 32;
const NONCE_LEN: usize = 12;

pub type DataKey = Zeroizing<[u8; DATA_KEY_LEN]>;

pub fn new_data_key() -> DataKey {
    let mut key = Zeroizing::new([0u8; DATA_KEY_LEN]);
    OsRng.fill_bytes(key.as_mut());
    key
}

/// Binds a ciphertext to the secret it belongs to, so a row copied onto
/// another organisation, name or version fails to decrypt.
pub fn value_aad(organisation: &str, name: &str, version: i64) -> Vec<u8> {
    framed(&[
        b"forest/org-secret/v1",
        organisation.as_bytes(),
        name.as_bytes(),
        &version.to_be_bytes(),
    ])
}

pub fn data_key_aad(organisation: &str, name: &str) -> Vec<u8> {
    framed(&[
        b"forest/org-secret-key/v1",
        organisation.as_bytes(),
        name.as_bytes(),
    ])
}

fn framed(fields: &[&[u8]]) -> Vec<u8> {
    let mut out = Vec::new();
    for field in fields {
        out.extend_from_slice(&(field.len() as u32).to_be_bytes());
        out.extend_from_slice(field);
    }
    out
}

/// AES-256-GCM with a fresh random nonce. Returns `(nonce, ciphertext)`.
pub fn seal(
    key: &[u8; DATA_KEY_LEN],
    plaintext: &[u8],
    aad: &[u8],
) -> anyhow::Result<(Vec<u8>, Vec<u8>)> {
    let cipher = Aes256Gcm::new_from_slice(key).context("data key")?;
    let mut nonce = [0u8; NONCE_LEN];
    OsRng.fill_bytes(&mut nonce);
    let ciphertext = cipher
        .encrypt(
            Nonce::from_slice(&nonce),
            Payload {
                msg: plaintext,
                aad,
            },
        )
        .map_err(|_| anyhow::anyhow!("encrypt secret"))?;
    Ok((nonce.to_vec(), ciphertext))
}

pub fn open(
    key: &[u8; DATA_KEY_LEN],
    nonce: &[u8],
    ciphertext: &[u8],
    aad: &[u8],
) -> anyhow::Result<Zeroizing<Vec<u8>>> {
    anyhow::ensure!(
        nonce.len() == NONCE_LEN,
        "stored nonce has the wrong length"
    );
    let cipher = Aes256Gcm::new_from_slice(key).context("data key")?;
    cipher
        .decrypt(
            Nonce::from_slice(nonce),
            Payload {
                msg: ciphertext,
                aad,
            },
        )
        .map(Zeroizing::new)
        .map_err(|_| anyhow::anyhow!("secret failed authentication; it was altered or moved"))
}

#[cfg(test)]
#[path = "crypto_tests.rs"]
mod tests;
