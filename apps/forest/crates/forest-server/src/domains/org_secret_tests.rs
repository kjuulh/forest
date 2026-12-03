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
        ..OrgSecret::default()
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
        ..OrgSecret::default()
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

fn active(versions: usize) -> AggregateRoot<OrgSecret> {
    let mut root = AggregateRoot::<OrgSecret>::new("acme/TOKEN".into());
    for _ in 0..versions {
        let events = set().handle(&root.state).unwrap();
        apply_all(&mut root, events);
    }
    root
}

fn configure(settings: SecretSettings) -> OrgSecretCommand {
    OrgSecretCommand::Configure {
        settings,
        by: "alice".into(),
        at: at(),
    }
}

fn disable(version: i64) -> OrgSecretCommand {
    OrgSecretCommand::DisableVersion {
        version,
        by: "alice".into(),
        at: at(),
    }
}

#[test]
fn configuring_records_only_what_changed() {
    let mut root = active(1);

    let events = configure(SecretSettings {
        description: Some("Dash0 ingest".into()),
        rotate_after_days: Some(Some(90)),
        policy: None,
        expected_policy: None,
    })
    .handle(&root.state)
    .unwrap();
    assert!(matches!(
        &events[..],
        [OrgSecretEvent::MetadataUpdated { description, rotate_after_days: Some(90), .. }]
            if description == "Dash0 ingest"
    ));
    apply_all(&mut root, events);

    let events = configure(SecretSettings {
        policy: Some(vec!["project:api".into(), "destination:prod-*".into()]),
        ..SecretSettings::default()
    })
    .handle(&root.state)
    .unwrap();
    assert!(matches!(
        &events[..],
        [OrgSecretEvent::PolicySet { selectors, .. }]
            if selectors == &["destination:prod-*".to_string(), "project:api".to_string()]
    ));
    apply_all(&mut root, events);
    assert_eq!(root.state.description, "Dash0 ingest");
    assert_eq!(root.state.rotate_after_days, Some(90));
}

#[test]
fn configuring_the_same_settings_again_records_nothing() {
    let mut root = active(1);
    let settings = SecretSettings {
        description: Some("x".into()),
        rotate_after_days: Some(Some(30)),
        policy: Some(vec!["project:api".into()]),
        expected_policy: None,
    };
    let events = configure(settings.clone()).handle(&root.state).unwrap();
    apply_all(&mut root, events);

    assert_eq!(configure(settings).handle(&root.state), Ok(vec![]));
}

#[test]
fn an_empty_policy_and_a_cleared_interval_are_recorded_as_such() {
    let mut root = active(1);
    let events = configure(SecretSettings {
        rotate_after_days: Some(Some(30)),
        policy: Some(vec!["project:api".into()]),
        ..SecretSettings::default()
    })
    .handle(&root.state)
    .unwrap();
    apply_all(&mut root, events);

    let events = configure(SecretSettings {
        rotate_after_days: Some(None),
        policy: Some(vec![]),
        ..SecretSettings::default()
    })
    .handle(&root.state)
    .unwrap();
    apply_all(&mut root, events);

    assert_eq!(root.state.rotate_after_days, None);
    assert!(root.state.policy.is_empty());
}

#[test]
fn invalid_settings_are_refused() {
    let root = active(1);
    for settings in [
        SecretSettings {
            rotate_after_days: Some(Some(0)),
            ..SecretSettings::default()
        },
        SecretSettings {
            rotate_after_days: Some(Some(MAX_ROTATE_AFTER_DAYS + 1)),
            ..SecretSettings::default()
        },
        SecretSettings {
            description: Some("two\nlines".into()),
            ..SecretSettings::default()
        },
        SecretSettings {
            policy: Some(vec!["team:x".into()]),
            ..SecretSettings::default()
        },
    ] {
        assert!(matches!(
            configure(settings).handle(&root.state),
            Err(OrgSecretError::Invalid(_))
        ));
    }
}

#[test]
fn a_policy_change_from_a_stale_read_is_refused() {
    let mut root = active(1);
    let events = configure(SecretSettings {
        policy: Some(vec!["destination:prod".into()]),
        ..SecretSettings::default()
    })
    .handle(&root.state)
    .unwrap();
    apply_all(&mut root, events);

    let stale = configure(SecretSettings {
        policy: Some(vec![]),
        expected_policy: Some(vec![]),
        ..SecretSettings::default()
    });
    assert_eq!(
        stale.handle(&root.state),
        Err(OrgSecretError::PolicyChanged)
    );

    let fresh = configure(SecretSettings {
        policy: Some(vec![]),
        expected_policy: Some(vec!["destination:prod".into()]),
        ..SecretSettings::default()
    });
    assert!(fresh.handle(&root.state).is_ok());
}

#[test]
fn a_missing_secret_cannot_be_configured_or_have_a_version_disabled() {
    let missing = OrgSecret::default();
    assert_eq!(
        configure(SecretSettings::default()).handle(&missing),
        Err(OrgSecretError::NotFound)
    );
    assert_eq!(disable(1).handle(&missing), Err(OrgSecretError::NotFound));
}

#[test]
fn disabling_a_version_is_recorded_once() {
    let mut root = active(2);

    let events = disable(1).handle(&root.state).unwrap();
    assert!(matches!(
        events[..],
        [OrgSecretEvent::VersionDisabled { version: 1, .. }]
    ));
    apply_all(&mut root, events);

    assert_eq!(disable(1).handle(&root.state), Ok(vec![]));
    assert!(root.state.disabled.contains(&1));
}

#[test]
fn only_versions_of_the_current_secret_can_be_disabled() {
    let mut root = active(2);
    let events = OrgSecretCommand::Delete {
        deleted_by: "a".into(),
        at: at(),
    }
    .handle(&root.state)
    .unwrap();
    apply_all(&mut root, events);
    let events = set().handle(&root.state).unwrap();
    apply_all(&mut root, events);

    assert_eq!(root.state.first_version, 3);
    assert_eq!(
        disable(2).handle(&root.state),
        Err(OrgSecretError::NoSuchVersion(2))
    );
    assert_eq!(
        disable(4).handle(&root.state),
        Err(OrgSecretError::NoSuchVersion(4))
    );
    assert!(disable(3).handle(&root.state).is_ok());
}

#[test]
fn deleting_a_secret_forgets_its_settings_and_disabled_versions() {
    let mut root = active(1);
    let events = configure(SecretSettings {
        description: Some("x".into()),
        policy: Some(vec!["project:api".into()]),
        ..SecretSettings::default()
    })
    .handle(&root.state)
    .unwrap();
    apply_all(&mut root, events);
    let events = disable(1).handle(&root.state).unwrap();
    apply_all(&mut root, events);
    let events = OrgSecretCommand::Delete {
        deleted_by: "a".into(),
        at: at(),
    }
    .handle(&root.state)
    .unwrap();
    apply_all(&mut root, events);

    assert_eq!(root.state.description, "");
    assert!(root.state.policy.is_empty());
    assert!(root.state.disabled.is_empty());
    assert_eq!(root.state.version, 1);
}
