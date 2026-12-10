use super::*;

#[test]
fn a_sealed_value_opens_with_the_same_key_and_binding() {
    let key = new_data_key();
    let aad = value_aad("acme", "DASH0_TOKEN", 1);

    let (nonce, ciphertext) = seal(&key, b"auth_value", &aad).unwrap();

    assert_eq!(
        open(&key, &nonce, &ciphertext, &aad).unwrap().as_slice(),
        b"auth_value"
    );
    assert!(!ciphertext.windows(10).any(|w| w == b"auth_value"));
}

#[test]
fn a_value_moved_to_another_organisation_name_or_version_does_not_open() {
    let key = new_data_key();
    let (nonce, ciphertext) = seal(&key, b"v", &value_aad("acme", "TOKEN", 3)).unwrap();

    for moved in [
        value_aad("other", "TOKEN", 3),
        value_aad("acme", "OTHER", 3),
        value_aad("acme", "TOKEN", 2),
    ] {
        assert!(open(&key, &nonce, &ciphertext, &moved).is_err());
    }
}

#[test]
fn another_key_does_not_open_a_value() {
    let aad = value_aad("acme", "TOKEN", 1);
    let (nonce, ciphertext) = seal(&new_data_key(), b"v", &aad).unwrap();

    assert!(open(&new_data_key(), &nonce, &ciphertext, &aad).is_err());
}

#[test]
fn a_flipped_ciphertext_bit_is_rejected() {
    let key = new_data_key();
    let aad = value_aad("acme", "TOKEN", 1);
    let (nonce, mut ciphertext) = seal(&key, b"value", &aad).unwrap();
    ciphertext[0] ^= 1;

    assert!(open(&key, &nonce, &ciphertext, &aad).is_err());
}

#[test]
fn every_seal_uses_a_fresh_nonce() {
    let key = new_data_key();
    let aad = value_aad("acme", "TOKEN", 1);

    let (a, _) = seal(&key, b"v", &aad).unwrap();
    let (b, _) = seal(&key, b"v", &aad).unwrap();

    assert_ne!(a, b);
}

#[test]
fn bindings_cannot_be_forged_by_shifting_separators() {
    assert_ne!(value_aad("a", "b\0c", 1), value_aad("a\0b", "c", 1));
}
