use zeroize::Zeroizing;

use super::*;
use crate::secrets::crypto::new_data_key;

fn local(byte: u8) -> KeyWrapper {
    KeyWrapper::new(KeyConfig::Local {
        master_key: Zeroizing::new(vec![byte; 32]),
    })
}

#[tokio::test]
async fn a_locally_wrapped_key_unwraps_for_the_same_secret() {
    let wrapper = local(7);
    let key = new_data_key();

    let w = wrapper.wrap(&key, "acme", "TOKEN").await.unwrap();
    let back = wrapper
        .unwrap(w.provider, &w.key_ref, &w.wrapped, "acme", "TOKEN")
        .await
        .unwrap();

    assert_eq!(back.as_ref(), key.as_ref());
    assert_eq!(w.provider, "local");
    assert!(w.key_ref.starts_with("local:"));
}

#[tokio::test]
async fn a_wrapped_key_does_not_unwrap_for_another_secret() {
    let wrapper = local(7);
    let w = wrapper
        .wrap(&new_data_key(), "acme", "TOKEN")
        .await
        .unwrap();

    for (org, name) in [("other", "TOKEN"), ("acme", "OTHER")] {
        assert!(
            wrapper
                .unwrap(w.provider, &w.key_ref, &w.wrapped, org, name)
                .await
                .is_err()
        );
    }
}

#[tokio::test]
async fn another_master_key_is_refused_by_fingerprint() {
    let w = local(7)
        .wrap(&new_data_key(), "acme", "TOKEN")
        .await
        .unwrap();

    let err = local(8)
        .unwrap(w.provider, &w.key_ref, &w.wrapped, "acme", "TOKEN")
        .await
        .unwrap_err();

    assert!(err.to_string().contains("different master key"), "{err}");
}

#[tokio::test]
async fn a_key_sealed_by_an_unconfigured_provider_is_refused() {
    let err = local(7)
        .unwrap(
            "kms",
            "arn:aws:kms:eu-west-1:1:key/x",
            b"blob",
            "acme",
            "TOKEN",
        )
        .await
        .unwrap_err();

    assert!(err.to_string().contains("not configured"), "{err}");
}

#[test]
fn the_fingerprint_does_not_reveal_the_master_key() {
    let key = vec![7u8; 32];
    let fingerprint = local_fingerprint(&key);

    assert!(!fingerprint.contains(&hex::encode(&key[..8])));
    assert_eq!(fingerprint.len(), "local:".len() + 16);
}
