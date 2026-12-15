use serde_json::{Value, json};

use super::*;

const DELIVERY: &str = "71cef9f0-6235-4eba-a0e5-e81f644b1548";
const PRIVATE: &str = "never-persist-this-title-or-branch";

fn decode(event: &str, data: Value) -> Result<Option<Observation>, InvalidObservation> {
    decode_verified(
        event,
        DELIVERY,
        &serde_json::to_vec(&data).unwrap(),
        NonZeroU64::MIN,
        NonZeroU64::new(2).unwrap(),
    )
}

fn pull() -> Value {
    json!({
        "action": "synchronize", "number": 59,
        "installation": {"id": 13}, "repository": {"id": 91},
        "pull_request": {"number": 59, "title": PRIVATE, "body": PRIVATE,
            "base": {"repo": {"id": 91}}, "head": {"ref": PRIVATE, "repo": {"id": 92}}}
    })
}

#[test]
fn fork_or_same_repository_delivery_is_a_trigger_not_a_trust_decision() {
    for id in [91, 92] {
        let mut payload = pull();
        payload["pull_request"]["head"]["repo"]["id"] = json!(id);
        let hint = decode("pull_request", payload).unwrap().unwrap();
        assert_eq!(
            hint.hint,
            Hint::PullRequest {
                number: NonZeroU64::new(59).unwrap()
            }
        );
        assert_eq!(hint.installation_id.get(), 13);
        assert_eq!(hint.repository_id.get(), 91);
        assert_eq!(hint.delivery_id.to_string(), DELIVERY);
        assert!(!serde_json::to_string(&hint).unwrap().contains(PRIVATE));
    }
}

#[test]
fn a_push_retains_no_branch_value_and_tags_do_not_wake_prs() {
    for (prefix, expected) in [
        ("refs/heads/", Some(Hint::BranchMoved)),
        ("refs/tags/", None),
    ] {
        let result = decode("push", json!({
            "ref": format!("{prefix}{PRIVATE}"), "installation": {"id":13}, "repository": {"id":91}, "commits":[{"message":PRIVATE}]
        })).unwrap();
        assert_eq!(result.map(|observation| observation.hint), expected);
        assert!(!serde_json::to_string(&result).unwrap().contains(PRIVATE));
    }
}

#[test]
fn a_json_escaped_branch_is_accepted_without_persisting_its_name() {
    let branch = format!("refs/heads/fix\"{PRIVATE}");
    let observed = decode(
        "push",
        json!({
            "ref":branch, "installation":{"id":13}, "repository":{"id":91}
        }),
    )
    .unwrap()
    .unwrap();
    assert_eq!(observed.hint, Hint::BranchMoved);
    assert!(!serde_json::to_string(&observed).unwrap().contains(PRIVATE));
}

#[test]
fn validation_updates_and_our_rerequests_wake_but_bot_completion_does_not_loop() {
    let id = NonZeroU64::new(11).unwrap();
    for (action, app, expected) in [
        (
            "completed",
            2,
            Some(Hint::ValidationFinished { check_run_id: id }),
        ),
        ("completed", 1, None),
        ("completed", 3, None),
        (
            "rerequested",
            1,
            Some(Hint::CheckRerequested { check_run_id: id }),
        ),
        ("rerequested", 2, None),
        ("created", 1, None),
    ] {
        let observed = decode("check_run", json!({
            "action":action, "installation":{"id":13}, "repository":{"id":91},
            "check_run":{"id":11,"app":{"id":app},"output":{"summary":PRIVATE},"external_id":PRIVATE}
        })).unwrap();
        assert_eq!(observed.map(|result| result.hint), expected);
        assert!(!serde_json::to_string(&observed).unwrap().contains(PRIVATE));
    }
}

#[test]
fn accepts_no_cross_repository_missing_identity_or_oversized_hints() {
    for (field, invalid) in [
        ("/pull_request/base/repo/id", json!(92)),
        ("/pull_request/number", json!(58)),
        ("/installation/id", json!(0)),
    ] {
        let mut malformed = pull();
        *malformed.pointer_mut(field).unwrap() = invalid;
        assert_eq!(
            decode("pull_request", malformed),
            Err(InvalidObservation::Payload)
        );
    }
    let body = serde_json::to_vec(&pull()).unwrap();
    for (id, body, expected) in [
        (
            "not-a-delivery",
            body.as_slice(),
            InvalidObservation::Delivery,
        ),
        (
            DELIVERY,
            &[b' '; MAX_BYTES + 1][..],
            InvalidObservation::TooLarge,
        ),
    ] {
        assert_eq!(
            decode_verified("pull_request", id, body, NonZeroU64::MIN, NonZeroU64::MIN),
            Err(expected)
        );
    }
}
