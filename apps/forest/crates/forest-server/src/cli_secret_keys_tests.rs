use base64::{Engine, prelude::BASE64_STANDARD};

use super::secret_keys;
use crate::secrets::KeyConfig;

#[test]
fn no_key_leaves_the_store_off() {
    assert!(secret_keys(None, None).unwrap().is_none());
    assert!(secret_keys(Some(""), Some("")).unwrap().is_none());
}

#[test]
fn both_providers_at_once_is_refused() {
    let key = BASE64_STANDARD.encode([1u8; 32]);
    assert!(secret_keys(Some("alias/forest-secrets"), Some(&key)).is_err());
}

#[test]
fn a_master_key_must_be_exactly_32_bytes_of_base64() {
    assert!(secret_keys(None, Some("not base64!")).is_err());
    assert!(secret_keys(None, Some(&BASE64_STANDARD.encode([1u8; 16]))).is_err());
    assert!(secret_keys(None, Some(&BASE64_STANDARD.encode([1u8; 33]))).is_err());
    assert!(matches!(
        secret_keys(None, Some(&BASE64_STANDARD.encode([1u8; 32]))).unwrap(),
        Some(KeyConfig::Local { .. })
    ));
}

#[test]
fn a_kms_key_selects_kms() {
    assert!(matches!(
        secret_keys(Some("alias/forest-secrets"), None).unwrap(),
        Some(KeyConfig::Kms { key_id }) if key_id == "alias/forest-secrets"
    ));
}
