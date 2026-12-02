use mire::{AggregateRoot, Command};

use super::*;

fn at() -> DateTime<Utc> {
    "2026-12-02T12:00:00Z".parse().unwrap()
}

fn set() -> OrgSecretCommand {
    OrgSecretCommand::Set {
        organisation: "acme".into(),
        name: "TOKEN".into(),
        set_by: "alice".into(),
        at: at(),
    }
}

fn apply_all(root: &mut AggregateRoot<OrgSecret>, events: Vec<OrgSecretEvent>) {
    root.record_many(events);
}

#[test]
fn setting_a_new_secret_starts_at_version_one() {
    let root = AggregateRoot::<OrgSecret>::new("acme/TOKEN".into());

    let events = set().handle(&root.state).unwrap();

    assert!(matches!(
        events[..],
        [OrgSecretEvent::Set { version: 1, .. }]
    ));
}

#[test]
fn replacing_a_value_bumps_the_version() {
    let mut root = AggregateRoot::<OrgSecret>::new("acme/TOKEN".into());
    let events = set().handle(&root.state).unwrap();
    apply_all(&mut root, events);

    let events = set().handle(&root.state).unwrap();

    assert!(matches!(
        events[..],
        [OrgSecretEvent::Set { version: 2, .. }]
    ));
}

#[test]
fn a_secret_set_again_after_deletion_never_reuses_a_version() {
    let mut root = AggregateRoot::<OrgSecret>::new("acme/TOKEN".into());
    let events = set().handle(&root.state).unwrap();
    apply_all(&mut root, events);
    let delete = OrgSecretCommand::Delete {
        deleted_by: "alice".into(),
        at: at(),
    };
    let events = delete.handle(&root.state).unwrap();
    apply_all(&mut root, events);

    let events = set().handle(&root.state).unwrap();

    assert!(matches!(
        events[..],
        [OrgSecretEvent::Set { version: 2, .. }]
    ));
    assert_eq!(root.state.status, OrgSecretStatus::Deleted);
}

#[test]
fn a_missing_or_deleted_secret_cannot_be_resealed_or_deleted() {
    let reseal = || OrgSecretCommand::Reseal {
        key_provider: "local".into(),
        key_ref: "local:x".into(),
        at: at(),
    };
    let delete = || OrgSecretCommand::Delete {
        deleted_by: "a".into(),
        at: at(),
    };
    let missing = OrgSecret::default();
    let deleted = OrgSecret {
        status: OrgSecretStatus::Deleted,
        version: 3,
    };

    for state in [&missing, &deleted] {
        assert_eq!(reseal().handle(state), Err(OrgSecretError::NotFound));
        assert_eq!(delete().handle(state), Err(OrgSecretError::NotFound));
    }
}

#[test]
fn resealing_keeps_the_version() {
    let state = OrgSecret {
        status: OrgSecretStatus::Active,
        version: 4,
    };

    let events = OrgSecretCommand::Reseal {
        key_provider: "kms".into(),
        key_ref: "arn:aws:kms:eu-west-1:1:key/k".into(),
        at: at(),
    }
    .handle(&state)
    .unwrap();

    assert!(matches!(
        events[..],
        [OrgSecretEvent::Resealed { version: 4, .. }]
    ));
}

#[test]
fn events_never_carry_key_material_or_values() {
    let json = serde_json::to_string(&OrgSecretEvent::Resealed {
        version: 1,
        key_provider: "kms".into(),
        key_ref: "arn".into(),
        at: at(),
    })
    .unwrap();

    for field in ["wrapped", "nonce", "ciphertext", "value"] {
        assert!(!json.contains(field), "{json}");
    }
}
