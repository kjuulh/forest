use chrono::{DateTime, Utc};
use mire::{AggregateRoot, Command};

use super::*;

const SCRIPT: &str =
    "if release.plan == () { require_human(\"no plan\") } else { approve(\"ok\") }";

fn at() -> DateTime<Utc> {
    "2026-12-03T12:00:00Z".parse().unwrap()
}

fn publish(script: &str) -> PolicyScriptCommand {
    PolicyScriptCommand::Publish {
        organisation: "acme".into(),
        name: "image-only".into(),
        script: script.into(),
        by: "alice".into(),
        at: at(),
    }
}

fn retire() -> PolicyScriptCommand {
    PolicyScriptCommand::Retire {
        by: "alice".into(),
        at: at(),
    }
}

fn root() -> AggregateRoot<PolicyScript> {
    AggregateRoot::new("acme/image-only")
}

/// The stored-event contract: the JSON the server wrote before this moved out of
/// `forest-server/src/domains/policy_script.rs`, and the `event_type` mire derives from
/// `#[mire(entity)]`. A change to either means old events stop loading.
#[test]
fn the_stored_events_keep_their_wire_shape() {
    use mire::EventData;

    let published = PolicyScriptEvent::Published {
        organisation: "acme".into(),
        name: "image-only".into(),
        version: 1,
        hash: "ab".repeat(32),
        script: "approve(\"ok\")".into(),
        published_by: "alice".into(),
        at: at(),
    };
    let retired = PolicyScriptEvent::Retired {
        version: 1,
        retired_by: "alice".into(),
        at: at(),
    };

    assert_eq!(
        serde_json::to_string(&published).unwrap(),
        r#"{"type":"published","organisation":"acme","name":"image-only","version":1,"hash":"abababababababababababababababababababababababababababababababab","script":"approve(\"ok\")","published_by":"alice","at":"2026-12-03T12:00:00Z"}"#
    );
    assert_eq!(
        serde_json::to_string(&retired).unwrap(),
        r#"{"type":"retired","version":1,"retired_by":"alice","at":"2026-12-03T12:00:00Z"}"#
    );
    assert_eq!(published.event_type(), "forest-policy-script.published");
    assert_eq!(retired.event_type(), "forest-policy-script.retired");
}

#[test]
fn publishing_a_new_script_records_version_one_with_its_hash() {
    let root = root();

    let events = publish(SCRIPT).handle(&root.state).unwrap();

    let [PolicyScriptEvent::Published { version, hash, .. }] = &events[..] else {
        panic!("{events:?}");
    };
    assert_eq!(*version, 1);
    assert_eq!(hash.len(), 64);
}

#[test]
fn publishing_the_same_content_again_records_nothing() {
    let mut root = root();
    root.record_many(publish(SCRIPT).handle(&root.state).unwrap());

    let events = publish(SCRIPT).handle(&root.state).unwrap();

    assert!(events.is_empty());
}

#[test]
fn publishing_changed_content_bumps_the_version() {
    let mut root = root();
    root.record_many(publish(SCRIPT).handle(&root.state).unwrap());

    let events = publish("deny(\"no\")").handle(&root.state).unwrap();

    assert!(matches!(
        events[..],
        [PolicyScriptEvent::Published { version: 2, .. }]
    ));
}

#[test]
fn a_script_that_does_not_compile_is_refused() {
    let err = publish("approve(").handle(&root().state).unwrap_err();

    assert!(matches!(err, PolicyScriptError::Invalid(m) if m.contains("does not compile")));
}

#[test]
fn a_script_over_the_size_limit_is_refused() {
    let script = format!("// {}\napprove(\"ok\")", "x".repeat(40 * 1024));

    let err = publish(&script).handle(&root().state).unwrap_err();

    assert!(matches!(err, PolicyScriptError::Invalid(m) if m.contains("limit")));
}

#[test]
fn names_outside_the_pattern_are_refused() {
    for name in [
        "",
        "-lead",
        "Upper",
        "has/slash",
        "under_score",
        &"a".repeat(64),
    ] {
        let err = PolicyScriptCommand::Publish {
            organisation: "acme".into(),
            name: name.into(),
            script: SCRIPT.into(),
            by: "alice".into(),
            at: at(),
        }
        .handle(&root().state)
        .unwrap_err();
        assert!(matches!(err, PolicyScriptError::Invalid(_)), "{name}");
    }
    assert!(is_valid_name("0-image-only"));
    assert!(is_valid_name(&"a".repeat(63)));
}

#[test]
fn retiring_a_missing_script_is_not_found_and_retiring_twice_records_nothing() {
    let mut root = root();
    assert_eq!(
        retire().handle(&root.state).unwrap_err(),
        PolicyScriptError::NotFound
    );
    root.record_many(publish(SCRIPT).handle(&root.state).unwrap());
    root.record_many(retire().handle(&root.state).unwrap());

    assert!(retire().handle(&root.state).unwrap().is_empty());
}

#[test]
fn republishing_a_retired_script_continues_its_versions() {
    let mut root = root();
    root.record_many(publish(SCRIPT).handle(&root.state).unwrap());
    root.record_many(retire().handle(&root.state).unwrap());

    let events = publish(SCRIPT).handle(&root.state).unwrap();

    assert!(matches!(
        events[..],
        [PolicyScriptEvent::Published { version: 2, .. }]
    ));
}

#[test]
fn a_policy_stops_taking_versions_at_the_limit() {
    let mut root = root();
    for i in 0..MAX_VERSIONS {
        let script = format!("approve(\"v{i}\")");
        root.record_many(publish(&script).handle(&root.state).unwrap());
    }
    assert_eq!(root.state.version, MAX_VERSIONS);

    let err = publish("approve(\"one more\")")
        .handle(&root.state)
        .unwrap_err();

    assert!(matches!(err, PolicyScriptError::Invalid(_)), "{err:?}");
}
