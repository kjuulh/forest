use mire::{Aggregate, AggregateRoot, Command, EventData};
use uuid::Uuid;

use super::{
    AnnotationMatchData, TriggerAggregate, TriggerCommand, TriggerError, TriggerEvent,
    TriggerPatterns, TriggerStatus, TriggerTargets, matches_trigger, stream_key,
};

fn root() -> AggregateRoot<TriggerAggregate> {
    AggregateRoot::new("proj123/my-trigger")
}

fn create_command(
    patterns: TriggerPatterns,
    targets: TriggerTargets,
    use_pipeline: bool,
) -> TriggerCommand {
    TriggerCommand::Create {
        trigger_id: Uuid::from_u128(7),
        project_id: Uuid::from_u128(1),
        name: "my-trigger".into(),
        patterns,
        targets,
        force_release: false,
        use_pipeline,
    }
}

fn create() -> TriggerCommand {
    create_command(
        TriggerPatterns {
            branch: Some("^main$".into()),
            ..TriggerPatterns::default()
        },
        TriggerTargets {
            environments: vec!["production".into()],
            destinations: vec![],
        },
        false,
    )
}

fn update(
    enabled: Option<bool>,
    patterns: Option<TriggerPatterns>,
    targets: Option<TriggerTargets>,
    force_release: Option<bool>,
    use_pipeline: Option<bool>,
) -> TriggerCommand {
    TriggerCommand::Update {
        enabled,
        patterns,
        targets,
        force_release,
        use_pipeline,
    }
}

/// Every refusal keeps the sentence clients read, so a change to one shows up here first.
#[test]
fn the_errors_keep_their_wording() {
    let cases = [
        (
            TriggerError::AlreadyExists("my-trigger".into()),
            "trigger 'my-trigger' already exists",
        ),
        (
            TriggerError::NoTargets,
            "at least one target_environment or target_destination is required (or use_pipeline=true)",
        ),
        (
            TriggerError::InvalidRegex {
                field: "branch_pattern",
                error: "unclosed character class".into(),
            },
            "invalid regex for branch_pattern: unclosed character class",
        ),
        (TriggerError::NotFound, "trigger does not exist"),
        (TriggerError::Deleted, "trigger has been deleted"),
        (TriggerError::AlreadyDeleted, "trigger is already deleted"),
    ];
    for (error, message) in cases {
        assert_eq!(error.to_string(), message);
    }
}

/// The stored-event contract: the JSON `forest-server/src/domains/trigger.rs` wrote, and the
/// `event_type` its `EventData` impl reported. A change to either stops old events loading.
#[test]
fn the_stored_events_keep_their_wire_shape() {
    let created = TriggerEvent::Created {
        trigger_id: Uuid::nil(),
        project_id: Uuid::from_u128(2),
        name: "my-trigger".into(),
        patterns: TriggerPatterns {
            branch: Some("^main$".into()),
            ..TriggerPatterns::default()
        },
        targets: TriggerTargets {
            environments: vec!["production".into()],
            destinations: vec![],
        },
        force_release: true,
        use_pipeline: false,
    };
    assert_eq!(created.event_type(), "trigger.created");
    assert_eq!(
        serde_json::to_string(&created).unwrap(),
        r#"{"type":"Created","trigger_id":"00000000-0000-0000-0000-000000000000","project_id":"00000000-0000-0000-0000-000000000002","name":"my-trigger","patterns":{"branch":"^main$","title":null,"author":null,"commit_message":null,"source_type":null},"targets":{"environments":["production"],"destinations":[]},"force_release":true,"use_pipeline":false}"#
    );

    let updated = TriggerEvent::Updated {
        patterns: Some(TriggerPatterns {
            branch: Some("main".into()),
            ..TriggerPatterns::default()
        }),
        targets: None,
        force_release: None,
        use_pipeline: Some(true),
    };
    assert_eq!(updated.event_type(), "trigger.updated");
    assert_eq!(
        serde_json::to_string(&updated).unwrap(),
        r#"{"type":"Updated","patterns":{"branch":"main","title":null,"author":null,"commit_message":null,"source_type":null},"targets":null,"force_release":null,"use_pipeline":true}"#
    );

    let toggled = TriggerEvent::EnabledToggled { enabled: false };
    assert_eq!(toggled.event_type(), "trigger.enabled_toggled");
    assert_eq!(
        serde_json::to_string(&toggled).unwrap(),
        r#"{"type":"EnabledToggled","enabled":false}"#
    );

    let deleted = TriggerEvent::Deleted;
    assert_eq!(deleted.event_type(), "trigger.deleted");
    assert_eq!(
        serde_json::to_string(&deleted).unwrap(),
        r#"{"type":"Deleted"}"#
    );

    for event in [created, updated, toggled, deleted] {
        let json = serde_json::to_value(&event).unwrap();
        let back: TriggerEvent = serde_json::from_value(json).unwrap();
        assert_eq!(event.event_type(), back.event_type());
    }
}

/// The pipeline's decision, without the pipeline: decide, then record.
fn decide(
    root: &mut AggregateRoot<TriggerAggregate>,
    command: TriggerCommand,
) -> Result<Vec<TriggerEvent>, TriggerError> {
    let events = command.handle(&root.state)?;
    root.record_many(events.clone());
    Ok(events)
}

fn created_root() -> AggregateRoot<TriggerAggregate> {
    let mut root = root();
    decide(&mut root, create()).unwrap();
    root
}

#[test]
fn create_records_event_and_sets_state() {
    let mut root = root();
    decide(&mut root, create()).unwrap();

    assert_eq!(root.state.status, TriggerStatus::Active);
    assert_eq!(root.state.trigger_id, Some(Uuid::from_u128(7)));
    assert_eq!(root.state.project_id, Some(Uuid::from_u128(1)));
    assert_eq!(root.state.name, "my-trigger");
    assert!(root.state.enabled);
    assert_eq!(root.state.patterns.branch.as_deref(), Some("^main$"));
    assert_eq!(root.state.targets.environments, vec!["production"]);
    assert!(!root.state.force_release);
    assert!(!root.state.use_pipeline);
    assert_eq!(root.pending_count(), 1);
}

#[test]
fn create_rejects_if_already_exists() {
    let mut root = created_root();
    let err = decide(&mut root, create()).unwrap_err();
    assert_eq!(err, TriggerError::AlreadyExists("my-trigger".into()));
}

#[test]
fn create_after_delete_starts_a_new_trigger() {
    let mut root = root();
    decide(&mut root, create()).unwrap();
    decide(&mut root, TriggerCommand::Delete).unwrap();

    decide(&mut root, create()).unwrap();
    assert_eq!(root.state.status, TriggerStatus::Active);
    assert_eq!(root.state.trigger_id, Some(Uuid::from_u128(7)));
}

#[test]
fn create_rejects_invalid_regex() {
    let mut root = root();
    let command = create_command(
        TriggerPatterns {
            branch: Some("[invalid".into()),
            ..TriggerPatterns::default()
        },
        TriggerTargets::default(),
        true,
    );

    let err = decide(&mut root, command).unwrap_err();
    assert!(matches!(err, TriggerError::InvalidRegex { .. }));
}

#[test]
fn create_rejects_no_targets() {
    let mut root = root();
    let command = create_command(TriggerPatterns::default(), TriggerTargets::default(), false);
    assert_eq!(
        decide(&mut root, command).unwrap_err(),
        TriggerError::NoTargets
    );
}

#[test]
fn create_allows_no_targets_with_use_pipeline() {
    let mut root = root();
    let command = create_command(TriggerPatterns::default(), TriggerTargets::default(), true);
    assert!(decide(&mut root, command).is_ok());
}

#[test]
fn update_changes_patterns() {
    let mut root = created_root();
    let new_patterns = TriggerPatterns {
        branch: Some("^release/.*".into()),
        title: Some(".*deploy.*".into()),
        ..TriggerPatterns::default()
    };
    decide(
        &mut root,
        update(None, Some(new_patterns.clone()), None, None, None),
    )
    .unwrap();

    assert_eq!(root.state.patterns, new_patterns);
    assert_eq!(root.pending_count(), 2);
}

#[test]
fn update_changes_targets_and_force_release() {
    let mut root = created_root();
    let new_targets = TriggerTargets {
        environments: vec!["staging".into(), "production".into()],
        destinations: vec!["dest-1".into()],
    };
    decide(
        &mut root,
        update(None, None, Some(new_targets.clone()), Some(true), None),
    )
    .unwrap();

    assert_eq!(root.state.targets, new_targets);
    assert!(root.state.force_release);
}

#[test]
fn update_toggles_enabled_before_it_updates() {
    let mut root = created_root();
    let events = decide(&mut root, update(Some(false), None, None, None, None)).unwrap();

    assert!(matches!(
        events.as_slice(),
        [TriggerEvent::EnabledToggled { enabled: false }]
    ));
    assert!(!root.state.enabled);
    assert_eq!(events.len(), 1, "an unchanged field records nothing");
}

#[test]
fn update_with_nothing_to_change_records_nothing() {
    let mut root = created_root();
    let events = decide(&mut root, update(Some(true), None, None, None, None)).unwrap();
    assert!(events.is_empty());
    assert_eq!(root.pending_count(), 1);
}

#[test]
fn update_rejects_non_existent() {
    let mut root = root();
    // A change, so the toggle runs: the default state already has `enabled` true, and a flag that
    // changes nothing is the empty decision above.
    assert_eq!(
        decide(&mut root, update(Some(false), None, None, None, None)).unwrap_err(),
        TriggerError::NotFound
    );
}

#[test]
fn update_rejects_a_deleted_trigger() {
    let mut root = created_root();
    decide(&mut root, TriggerCommand::Delete).unwrap();
    assert_eq!(
        decide(
            &mut root,
            update(None, Some(TriggerPatterns::default()), None, None, None)
        )
        .unwrap_err(),
        TriggerError::Deleted
    );
}

/// The order the legacy aggregate kept: an update with nothing to do decides nothing at all, so the
/// store reads the projection back instead of refusing first. That is how an orphan row stayed
/// readable, and why the readback error is the store's, not the command's.
#[test]
fn an_empty_update_decides_nothing_even_off_a_missing_stream() {
    let mut root = root();
    assert!(
        decide(&mut root, update(None, None, None, None, None))
            .unwrap()
            .is_empty()
    );
    assert_eq!(root.pending_count(), 0);
}

#[test]
fn update_rejects_invalid_regex() {
    let mut root = created_root();
    let patterns = TriggerPatterns {
        branch: Some("[bad".into()),
        ..TriggerPatterns::default()
    };
    assert!(matches!(
        decide(&mut root, update(None, Some(patterns), None, None, None)).unwrap_err(),
        TriggerError::InvalidRegex { .. }
    ));
}

#[test]
fn delete_transitions_to_deleted() {
    let mut root = created_root();
    decide(&mut root, TriggerCommand::Delete).unwrap();

    assert_eq!(root.state.status, TriggerStatus::Deleted);
    assert_eq!(root.pending_count(), 2);
}

#[test]
fn delete_preserves_fields() {
    let mut root = created_root();
    decide(&mut root, TriggerCommand::Delete).unwrap();

    assert_eq!(root.state.trigger_id, Some(Uuid::from_u128(7)));
    assert_eq!(root.state.name, "my-trigger");
    assert_eq!(root.state.patterns.branch.as_deref(), Some("^main$"));
}

#[test]
fn delete_rejects_non_existent() {
    let mut root = root();
    assert_eq!(
        decide(&mut root, TriggerCommand::Delete).unwrap_err(),
        TriggerError::NotFound
    );
}

#[test]
fn delete_rejects_already_deleted() {
    let mut root = created_root();
    decide(&mut root, TriggerCommand::Delete).unwrap();
    assert_eq!(
        decide(&mut root, TriggerCommand::Delete).unwrap_err(),
        TriggerError::AlreadyDeleted
    );
}

#[test]
fn hydrate_replays_full_lifecycle() {
    let mut root = created_root();
    decide(&mut root, update(Some(false), None, None, None, None)).unwrap();
    decide(
        &mut root,
        update(
            None,
            Some(TriggerPatterns {
                branch: Some("^release/.*".into()),
                ..TriggerPatterns::default()
            }),
            None,
            Some(true),
            None,
        ),
    )
    .unwrap();
    decide(&mut root, TriggerCommand::Delete).unwrap();

    let events: Vec<_> = root
        .take_pending()
        .into_iter()
        .enumerate()
        .map(|(i, e)| mire::RecordedEvent {
            global_position: i as i64 + 1,
            stream_id: "trigger-proj123/my-trigger".into(),
            stream_version: i as i64 + 1,
            event_type: e.event_type().into(),
            data: serde_json::to_value(&e).unwrap(),
            metadata: serde_json::json!({}),
            transaction_id: (i as i64 + 1) as u64,
            created_at: "2026-12-15T12:00:00Z".parse().unwrap(),
        })
        .collect();
    assert_eq!(events.len(), 4);

    let replayed = AggregateRoot::<TriggerAggregate>::hydrate(
        "trigger-proj123/my-trigger".into(),
        &events,
        events.len() as i64,
    )
    .expect("valid contiguous event history");

    assert_eq!(replayed.state.status, TriggerStatus::Deleted);
    assert_eq!(replayed.state.trigger_id, Some(Uuid::from_u128(7)));
    assert!(!replayed.state.enabled);
    assert_eq!(
        replayed.state.patterns.branch.as_deref(),
        Some("^release/.*")
    );
    assert!(replayed.state.force_release);
}

#[test]
fn hydrate_empty_events_gives_non_existent() {
    let root = AggregateRoot::<TriggerAggregate>::hydrate("trigger-x/y".into(), &[], 0)
        .expect("valid contiguous event history");
    assert_eq!(root.state.status, TriggerStatus::NonExistent);
}

/// The annotation the matching tests decide against, with only the branch varying.
fn annotation(branch: Option<&str>) -> AnnotationMatchData {
    AnnotationMatchData {
        branch: branch.map(str::to_owned),
        title: "x".into(),
        author: None,
        commit_message: None,
        source_type: None,
    }
}

/// Whether the annotation matched, for the cases where the invalid-pattern report is not the point.
fn matched(patterns: &TriggerPatterns, data: &AnnotationMatchData) -> bool {
    matches_trigger(patterns, data).0
}

#[test]
fn matches_trigger_all_none_patterns_matches_everything() {
    let patterns = TriggerPatterns::default();
    let data = AnnotationMatchData {
        branch: Some("main".into()),
        title: "deploy".into(),
        author: Some("alice".into()),
        commit_message: Some("fix bug".into()),
        source_type: Some("ci".into()),
    };
    let (did_match, invalid) = matches_trigger(&patterns, &data);
    assert!(did_match);
    assert!(invalid.is_empty());
}

#[test]
fn matches_trigger_branch_pattern_filters() {
    let patterns = TriggerPatterns {
        branch: Some("^main$".into()),
        ..TriggerPatterns::default()
    };
    assert!(matched(&patterns, &annotation(Some("main"))));
    assert!(!matched(&patterns, &annotation(Some("develop"))));
    assert!(!matched(&patterns, &annotation(None)));
}

/// A stored pattern that does not compile is handed to the caller, which logs it: the domain says
/// nothing itself, and the value it reports is the one the store's warning named.
#[test]
fn matches_trigger_reports_a_pattern_that_does_not_compile() {
    let patterns = TriggerPatterns {
        branch: Some("[invalid".into()),
        ..TriggerPatterns::default()
    };
    let (matched, invalid) = matches_trigger(&patterns, &annotation(Some("main")));

    assert!(!matched, "a pattern that cannot compile never matches");
    assert_eq!(invalid.len(), 1);
    assert_eq!(invalid[0].pattern, "[invalid");
    assert!(!invalid[0].error.is_empty(), "the reason comes from regex");
}

/// The fields are decided in order and the first failure ends the decision, as the store's `&&`
/// chain always did, so a pattern nothing reached is not reported.
#[test]
fn matches_trigger_does_not_report_a_pattern_it_never_reaches() {
    let patterns = TriggerPatterns {
        branch: Some("^main$".into()),
        title: Some("[also-invalid".into()),
        ..TriggerPatterns::default()
    };
    let (matched, invalid) = matches_trigger(&patterns, &annotation(Some("develop")));

    assert!(!matched);
    assert!(invalid.is_empty());
}

#[test]
fn a_live_absent_value_still_short_circuits_an_invalid_pattern() {
    let patterns = TriggerPatterns {
        branch: Some("[invalid".into()),
        ..TriggerPatterns::default()
    };
    let (matched, invalid) = matches_trigger(&patterns, &annotation(None));
    assert!(!matched);
    assert!(invalid.is_empty());
}

#[test]
fn stream_key_format() {
    let id = Uuid::nil();
    assert_eq!(stream_key(&id, "my-trigger"), format!("{id}/my-trigger"));
    assert_eq!(
        TriggerAggregate::stream_category(),
        "trigger",
        "stored streams are named trigger-<project>/<name>"
    );
}

#[test]
fn default_aggregate_is_non_existent() {
    let root = root();
    assert_eq!(root.state.status, TriggerStatus::NonExistent);
    assert_eq!(root.state.trigger_id, None);
    assert!(root.state.enabled);
    assert!(!root.has_pending());
}
