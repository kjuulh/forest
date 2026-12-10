use std::sync::Mutex;

use super::*;

const CONFIG: &[u8] =
    br#"{"type":"webhook","url":"https://example.invalid/hook","secret":"fake-signing-secret"}"#;
const LOCAL: &[u8] = b"independent-local-config-key-0123456789";
const LEGACY: &[u8] = b"legacy-xor-key-exposed-by-old-rows-0123";

/// Wraps like KMS does: the wrapped key only opens with the same context.
#[derive(Default)]
struct FakeKms {
    contexts: Mutex<Vec<(String, String)>>,
}

impl FakeKms {
    fn key() -> DataKey {
        Zeroizing::new([7u8; 32])
    }
}

#[async_trait::async_trait]
impl DataKeyWrapper for FakeKms {
    async fn wrap(&self, key: &DataKey, row: &RowContext<'_>) -> Result<(String, Vec<u8>), String> {
        self.contexts
            .lock()
            .unwrap()
            .push((row.organisation.into(), row.integration.into()));
        aead_seal(&Self::key(), row, key.as_ref())
            .map(|w| ("arn:aws:kms:eu-west-1:1:key/fake".to_string(), w))
            .map_err(|e| e.to_string())
    }

    async fn unwrap(&self, key_ref: &str, wrapped: &[u8], row: &RowContext<'_>) -> Result<DataKey, String> {
        assert_eq!(key_ref, "arn:aws:kms:eu-west-1:1:key/fake");
        let plain = aead_open(&Self::key(), row, wrapped).map_err(|e| e.to_string())?;
        to_data_key(&plain).ok_or_else(|| "length".into())
    }
}

fn row<'a>(organisation: &'a str, integration: &'a str) -> RowContext<'a> {
    RowContext { organisation, integration }
}

fn kms_keys(kms: Arc<FakeKms>) -> IntegrationKeys {
    IntegrationKeys::new(Sealer::Kms(kms), None, None)
}

fn local_keys() -> IntegrationKeys {
    IntegrationKeys::new(Sealer::Local(LocalKey::from_config(LOCAL).unwrap()), None, None)
}

fn contains(haystack: &[u8], needle: &[u8]) -> bool {
    haystack.windows(needle.len()).any(|w| w == needle)
}

#[tokio::test]
async fn kms_sealing_wraps_a_data_key_per_row_bound_to_organisation_and_integration() {
    let kms = Arc::new(FakeKms::default());
    let keys = kms_keys(kms.clone());

    let sealed = keys.seal(&row("acme", "id-1"), CONFIG).await.unwrap();

    assert_eq!(IntegrationKeys::format_of(&sealed), StoredFormat::Kms);
    assert!(!contains(&sealed, b"fake-signing-secret"));
    assert_eq!(*kms.contexts.lock().unwrap(), [("acme".to_string(), "id-1".to_string())]);
    assert_eq!(keys.open(&row("acme", "id-1"), &sealed).await.unwrap().as_slice(), CONFIG);
}

#[tokio::test]
async fn each_kms_seal_draws_a_fresh_data_key() {
    let keys = kms_keys(Arc::new(FakeKms::default()));
    let a = keys.seal(&row("acme", "id-1"), CONFIG).await.unwrap();
    let b = keys.seal(&row("acme", "id-1"), CONFIG).await.unwrap();
    assert_ne!(a, b);
}

#[tokio::test]
async fn a_config_moved_to_another_row_or_organisation_fails() {
    for keys in [kms_keys(Arc::new(FakeKms::default())), local_keys()] {
        let sealed = keys.seal(&row("acme", "id-1"), CONFIG).await.unwrap();
        assert_eq!(keys.open(&row("acme", "id-2"), &sealed).await.unwrap_err(), ConfigCryptoError::Open);
        assert_eq!(keys.open(&row("other", "id-1"), &sealed).await.unwrap_err(), ConfigCryptoError::Open);
    }
}

#[tokio::test]
async fn an_altered_row_fails() {
    for keys in [kms_keys(Arc::new(FakeKms::default())), local_keys()] {
        let mut sealed = keys.seal(&row("acme", "id-1"), CONFIG).await.unwrap();
        let last = sealed.len() - 1;
        sealed[last] ^= 1;
        assert_eq!(keys.open(&row("acme", "id-1"), &sealed).await.unwrap_err(), ConfigCryptoError::Open);
    }
}

#[tokio::test]
async fn a_local_row_does_not_open_under_another_local_key() {
    let sealed = local_keys().seal(&row("acme", "id-1"), CONFIG).await.unwrap();
    let other = IntegrationKeys::new(
        Sealer::Local(LocalKey::from_config(b"another-local-config-key-0123456789ab").unwrap()),
        None,
        None,
    );
    assert_eq!(other.open(&row("acme", "id-1"), &sealed).await.unwrap_err(), ConfigCryptoError::Open);
}

#[tokio::test]
async fn a_kms_server_still_opens_rows_its_local_key_sealed() {
    let sealed = local_keys().seal(&row("acme", "id-1"), CONFIG).await.unwrap();
    let keys = IntegrationKeys::new(
        Sealer::Kms(Arc::new(FakeKms::default())),
        Some(LocalKey::from_config(LOCAL).unwrap()),
        None,
    );
    assert_eq!(keys.open(&row("acme", "id-1"), &sealed).await.unwrap().as_slice(), CONFIG);
}

#[tokio::test]
async fn a_row_needs_the_key_it_was_sealed_with() {
    let sealed = kms_keys(Arc::new(FakeKms::default()))
        .seal(&row("acme", "id-1"), CONFIG)
        .await
        .unwrap();
    assert_eq!(
        local_keys().open(&row("acme", "id-1"), &sealed).await.unwrap_err(),
        ConfigCryptoError::MissingKey("KMS")
    );
}

#[tokio::test]
async fn a_legacy_xor_row_opens_only_with_the_legacy_key() {
    let legacy_row = xor(CONFIG, LEGACY);
    assert_eq!(IntegrationKeys::format_of(&legacy_row), StoredFormat::Legacy);
    assert!(matches!(
        local_keys().open(&row("acme", "id-1"), &legacy_row).await,
        Err(ConfigCryptoError::MissingKey(_))
    ));
    let keys = IntegrationKeys::new(
        Sealer::Local(LocalKey::from_config(LOCAL).unwrap()),
        None,
        Some(Zeroizing::new(LEGACY.to_vec())),
    );
    assert_eq!(keys.open(&row("acme", "id-1"), &legacy_row).await.unwrap().as_slice(), CONFIG);
}

#[test]
fn a_local_key_is_base64_or_raw_and_at_least_32_bytes() {
    use base64::Engine;
    let b64 = base64::engine::general_purpose::STANDARD.encode([9u8; 32]);
    assert!(LocalKey::from_config(b64.as_bytes()).is_ok());
    assert!(LocalKey::from_config(LOCAL).is_ok());
    assert_eq!(LocalKey::from_config(b"short").err(), Some(ConfigCryptoError::KeyTooShort));
    let short_b64 = base64::engine::general_purpose::STANDARD.encode([9u8; 16]);
    assert_eq!(LocalKey::from_config(short_b64.as_bytes()).err(), Some(ConfigCryptoError::KeyTooShort));
}
