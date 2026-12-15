use serde_json::{Value, json};

use super::*;

// Synthetic GitHub-shaped token, signed offline. Only its public key is retained.
pub(super) const JWKS: &str = r#"{"keys":[{"kty":"RSA","kid":"test-only-rsa-key","alg":"RS256","use":"sig","n":"wTk2JlGNvx-PHZwelQvF7yNrsAEID4gGLxgCn9PTOeNahHQHyX7rEfuqYjR2m0Q8xqmcwSbSqrUmrHBdECrQiHevM6qniMk-On4u-lUI9LNMQZpzia5rYpxKazlRh9yD9akV13jZktx1s7V_iNbLtWy_hqVwEroQqYWo11f_dg_0y7T8hOkFXQs5_i3P283Xf6fAzPfaZiF6Y56WWPbUqKBEAoA8lyFqH2wevrvKw8jWVd_6qBKEtPKePP93AdCuY-YmiXs3xgTqDwWdAGFW7LPqdjWypEVfoWNsk_AScl7K8C2tn977ACM7BRMq1EGVzZF7akFNlRgbGrpyAZkfXw","e":"AQAB"}]}"#;
pub(super) const TOKEN: &str = concat!(
    "eyJhbGciOiJSUzI1NiIsImtpZCI6InRlc3Qtb25seS1yc2Eta2V5IiwidHlwIjoiSldUIn0.eyJpc3MiOiJodHRwczovL3Rva2Vu",
    "LmFjdGlvbnMuZ2l0aHVidXNlcmNvbnRlbnQuY29tIiwiYXVkIjoidXJuOmZvcmVzdDp0ZXN0OnJlbGVhc2UiLCJleHAiOjExMDAs",
    "ImlhdCI6OTUwLCJuYmYiOjk1MCwicmVwb3NpdG9yeV9pZCI6IjQyIiwicmVwb3NpdG9yeV9vd25lcl9pZCI6IjciLCJydW5faWQi",
    "OiI5MDAiLCJydW5fYXR0ZW1wdCI6IjIiLCJyZWYiOiJyZWZzL2hlYWRzL21haW4iLCJyZWZfdHlwZSI6ImJyYW5jaCIsInJlZl9w",
    "cm90ZWN0ZWQiOiJ0cnVlIiwiZXZlbnRfbmFtZSI6InB1c2giLCJzaGEiOiJhYWFhYWFhYWFhYWFhYWFhYWFhYWFhYWFhYWFhYWFh",
    "YWFhYWFhYWFhIiwid29ya2Zsb3dfc2hhIjoiYWFhYWFhYWFhYWFhYWFhYWFhYWFhYWFhYWFhYWFhYWFhYWFhYWFhYSIsIndvcmtm",
    "bG93X3JlZiI6ImZpeHR1cmUvZGVtby8uZ2l0aHViL3dvcmtmbG93cy9yZWxlYXNlLnltbEByZWZzL2hlYWRzL21haW4iLCJqb2Jf",
    "d29ya2Zsb3dfcmVmIjoiZml4dHVyZS93b3JrZmxvd3MvLmdpdGh1Yi93b3JrZmxvd3MvcHJvZHVjZXIueW1sQGJiYmJiYmJiYmJi",
    "YmJiYmJiYmJiYmJiYmJiYmJiYmJiYmJiYmJiYmIiLCJqb2Jfd29ya2Zsb3dfc2hhIjoiYmJiYmJiYmJiYmJiYmJiYmJiYmJiYmJi",
    "YmJiYmJiYmJiYmJiYmJiYiJ9.LWFZhB4P43xElymSjycixjiz5BrIhewiXuk-bnDdTlqrlzr4w3ZgaTrQ3zs6NUz5ecqeZLQu2km",
    "e2b6y56l1Ln7yQ1yP6Bya65oaXDmC2WOaEaomlYIdOGEKJTtNaKkw7ydr2z8b6TP1LANvsjLnYvL61p2GkNvTFzK97jMUJFnzm2L",
    "qfOv75IyX1javIbGAjfUzFATWm9DbP65t1im1dIFDtWMLAU7YcqDQ6OILxidWZxsU7LAkufk8KJ4I7aDLuB5m55Ix7lcH9Zh3nxx",
    "TnUK_LAKAKzQG0I8TD7MLabJ_9186YzpiX_tdeNg8yUmgoJ0zkUD-7oIHF3vV9SuI6g",
);
const REUSABLE: &str = "fixture/workflows/.github/workflows/producer.yml";
const CALLER: &str = "fixture/demo/.github/workflows/release.yml@refs/heads/main";
const REV: &str = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";

pub(super) fn producer() -> Producer<'static> {
    Producer {
        audience: "urn:forest:test:release",
        repository_id: NonZeroU64::new(42).unwrap(),
        owner_id: NonZeroU64::new(7).unwrap(),
        caller_ref: CALLER,
        reusable_path: REUSABLE,
        reusable_sha: REV,
    }
}

fn claims() -> Value {
    decode_json(TOKEN.split('.').nth(1).unwrap()).unwrap()
}

#[test]
fn a_valid_signed_push_identifies_only_its_registered_run() {
    let keys = IssuerKeys::from_github_jwks(JWKS.as_bytes()).unwrap();
    let run = keys.verify(TOKEN, &producer(), 1000).unwrap();
    assert_eq!(run.repository_id().get(), 42);
    assert_eq!(run.run_id().get(), 900);
    assert_eq!(run.run_attempt().get(), 2);
    assert_eq!(run.commit(), "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa");
    assert_eq!(
        keys.verify(TOKEN, &producer(), 1100),
        Err(VerifyError::InvalidWindow)
    );
    assert_eq!(
        keys.verify(TOKEN, &producer(), 949),
        Err(VerifyError::InvalidWindow)
    );
    let other_tenant = Producer {
        repository_id: NonZeroU64::new(43).unwrap(),
        ..producer()
    };
    assert_eq!(
        keys.verify(TOKEN, &other_tenant, 1000),
        Err(VerifyError::UnregisteredProducer)
    );
}

#[test]
fn a_payload_change_cannot_borrow_the_original_signature() {
    let keys = IssuerKeys::from_github_jwks(JWKS.as_bytes()).unwrap();
    let segments: Vec<_> = TOKEN.split('.').collect();
    let mut body = claims();
    body["run_id"] = json!("901");
    let body = URL_SAFE_NO_PAD.encode(serde_json::to_vec(&body).unwrap());
    let altered = format!("{}.{body}.{}", segments[0], segments[2]);
    assert_eq!(
        keys.verify(&altered, &producer(), 1000),
        Err(VerifyError::InvalidSignature)
    );
}

#[test]
fn signed_claim_policy_rejects_non_push_cross_scope_or_mutable_workflows() {
    for (field, replacement) in [
        ("event_name", json!("pull_request")),
        ("ref_protected", json!("false")),
        ("ref", json!("refs/heads/staging")),
        ("ref_type", json!("tag")),
        ("repository_owner_id", json!("8")),
        (
            "workflow_ref",
            json!("fixture/demo/.github/workflows/other.yml@refs/heads/main"),
        ),
        ("workflow_sha", json!(REV)),
        (
            "job_workflow_ref",
            json!(format!("{REUSABLE}@refs/heads/main")),
        ),
        (
            "job_workflow_sha",
            json!("aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"),
        ),
        ("aud", json!("urn:forest:another-deployment")),
        ("iss", json!("https://example.invalid")),
    ] {
        let mut body = claims();
        body[field] = replacement;
        let claims: Claims = serde_json::from_value(body).unwrap();
        assert_eq!(
            claims.bind(&producer(), 1000),
            Err(VerifyError::UnregisteredProducer),
            "{field}"
        );
    }
    let mut missing = claims();
    missing.as_object_mut().unwrap().remove("ref_protected");
    assert!(serde_json::from_value::<Claims>(missing).is_err());
}

#[test]
fn an_ambiguous_jwks_or_an_untrusted_algorithm_is_refused() {
    let mut json: Value = serde_json::from_str(JWKS).unwrap();
    let keys = json["keys"].as_array_mut().unwrap();
    keys.push(keys[0].clone());
    assert!(matches!(
        IssuerKeys::from_github_jwks(&serde_json::to_vec(&json).unwrap()),
        Err(VerifyError::InvalidKeys)
    ));
    let keys = IssuerKeys::from_github_jwks(JWKS.as_bytes()).unwrap();
    let (_, remaining) = TOKEN.split_once('.').unwrap();
    for (alg, kid, reason) in [
        ("none", "test-only-rsa-key", VerifyError::InvalidToken),
        ("RS256", "elsewhere", VerifyError::UnknownKey),
    ] {
        let header =
            URL_SAFE_NO_PAD.encode(serde_json::to_vec(&json!({"alg":alg,"kid":kid})).unwrap());
        assert_eq!(
            keys.verify(&format!("{header}.{remaining}"), &producer(), 1000),
            Err(reason)
        );
    }
}
