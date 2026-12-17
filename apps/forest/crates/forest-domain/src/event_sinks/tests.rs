use chrono::{DateTime, Utc};
use mire::{AggregateRoot, Command};

use super::*;

fn at() -> DateTime<Utc> {
    "2026-12-03T12:00:00Z".parse().unwrap()
}

fn definition() -> Definition {
    Definition {
        sink: "dash0".into(),
        credential: Some("dash0-ingest".into()),
        filters: Filters {
            event_types: vec!["deployment.*".into()],
            ..Filters::default()
        },
        mapping: "#{}".into(),
        enabled: true,
    }
}

fn create(id: &str, definition: Definition) -> EventSinkCommand {
    EventSinkCommand::Create {
        id: id.into(),
        organisation: "acme".into(),
        name: "dash0".into(),
        definition,
        by: "alice".into(),
        at: at(),
    }
}

fn import(id: &str) -> EventSinkCommand {
    EventSinkCommand::Import {
        id: id.into(),
        organisation: "acme".into(),
        name: "dash0".into(),
        definition: definition(),
        by: "service-account".into(),
        at: at(),
    }
}

fn delete() -> EventSinkCommand {
    EventSinkCommand::Delete {
        by: "alice".into(),
        at: at(),
    }
}

fn run(root: &mut AggregateRoot<EventSink>, command: EventSinkCommand) -> usize {
    let events = command.handle(&root.state).unwrap();
    let n = events.len();
    root.record_many(events);
    n
}

fn root() -> AggregateRoot<EventSink> {
    AggregateRoot::<EventSink>::new(&stream_id("acme", "dash0"))
}

#[test]
fn creating_a_sink_records_its_id_and_definition() {
    let mut root = root();

    run(&mut root, create("id-1", definition()));

    assert_eq!(root.state.status, EventSinkStatus::Active);
    assert_eq!(root.state.id, "id-1");
    assert_eq!(root.state.definition, definition());
}

#[test]
fn creating_the_same_definition_again_records_nothing() {
    let mut root = root();
    run(&mut root, create("id-1", definition()));

    assert_eq!(run(&mut root, create("id-2", definition())), 0);
    assert_eq!(root.state.id, "id-1");
}

#[test]
fn creating_over_a_different_definition_is_refused() {
    let mut root = root();
    run(&mut root, create("id-1", definition()));
    let other = Definition {
        enabled: false,
        ..definition()
    };

    let err = create("id-2", other).handle(&root.state).unwrap_err();

    assert_eq!(err, EventSinkError::AlreadyExists);
}

#[test]
fn a_sink_created_again_after_a_delete_gets_the_new_id() {
    let mut root = root();
    run(&mut root, create("id-1", definition()));
    run(&mut root, delete());

    run(&mut root, create("id-2", definition()));

    assert_eq!(root.state.status, EventSinkStatus::Active);
    assert_eq!(root.state.id, "id-2");
}

#[test]
fn an_unchanged_configuration_records_nothing() {
    let mut root = root();
    run(&mut root, create("id-1", definition()));

    let n = run(
        &mut root,
        EventSinkCommand::Configure {
            definition: definition(),
            by: "alice".into(),
            at: at(),
        },
    );

    assert_eq!(n, 0);
}

#[test]
fn configuring_records_the_whole_new_definition() {
    let mut root = root();
    run(&mut root, create("id-1", definition()));
    let paused = Definition {
        enabled: false,
        ..definition()
    };

    let events = EventSinkCommand::Configure {
        definition: paused.clone(),
        by: "alice".into(),
        at: at(),
    }
    .handle(&root.state)
    .unwrap();

    assert!(
        matches!(&events[..], [EventSinkEvent::Configured { definition, .. }] if *definition == paused)
    );
}

#[test]
fn configuring_or_deleting_a_missing_sink_is_not_found() {
    let root = root();

    let configure = EventSinkCommand::Configure {
        definition: definition(),
        by: "alice".into(),
        at: at(),
    };

    assert_eq!(
        configure.handle(&root.state).unwrap_err(),
        EventSinkError::NotFound
    );
    assert_eq!(
        delete().handle(&root.state).unwrap_err(),
        EventSinkError::NotFound
    );
}

#[test]
fn importing_the_same_id_twice_records_nothing_the_second_time() {
    let mut root = root();
    assert_eq!(run(&mut root, import("legacy-id")), 1);

    assert_eq!(run(&mut root, import("legacy-id")), 0);
}

#[test]
fn a_sink_deleted_after_import_is_not_brought_back_by_a_repeated_import() {
    let mut root = root();
    run(&mut root, import("legacy-id"));
    run(&mut root, delete());

    assert_eq!(run(&mut root, import("legacy-id")), 0);
    assert_eq!(root.state.status, EventSinkStatus::Deleted);
}

#[test]
fn importing_over_a_sink_with_another_id_is_refused() {
    let mut root = root();
    run(&mut root, create("id-1", definition()));

    assert_eq!(
        import("legacy-id").handle(&root.state).unwrap_err(),
        EventSinkError::AlreadyExists
    );
}

#[test]
fn normalising_trims_and_drops_empty_and_repeated_entries() {
    let raw = Definition {
        sink: " dash0 ".into(),
        credential: Some("  ".into()),
        filters: Filters {
            projects: vec![" api ".into(), "".into(), "api".into()],
            environments: vec![],
            event_types: vec!["deployment.*".into(), " deployment.* ".into()],
        },
        mapping: "#{}".into(),
        enabled: true,
    };

    let def = normalise(raw).unwrap();

    assert_eq!(def.sink, "dash0");
    assert_eq!(def.credential, None);
    assert_eq!(def.filters.projects, vec!["api"]);
    assert_eq!(def.filters.event_types, vec!["deployment.*"]);
}

#[test]
fn wildcards_other_than_a_trailing_dot_star_on_event_types_are_refused() {
    let with = |filters: Filters| {
        normalise(Definition {
            filters,
            ..definition()
        })
    };

    assert!(
        with(Filters {
            event_types: vec!["*".into()],
            ..Filters::default()
        })
        .is_err()
    );
    assert!(
        with(Filters {
            event_types: vec!["deploy*".into()],
            ..Filters::default()
        })
        .is_err()
    );
    assert!(
        with(Filters {
            projects: vec!["api.*".into()],
            ..Filters::default()
        })
        .is_err()
    );
    assert!(
        with(Filters {
            environments: vec!["a,b".into()],
            ..Filters::default()
        })
        .is_err()
    );
}

#[test]
fn a_credential_must_be_a_secret_name() {
    let def = Definition {
        credential: Some("secret://acme/x".into()),
        ..definition()
    };

    assert!(normalise(def).is_err());
}

#[test]
fn sink_names_exclude_the_stream_separator() {
    assert!(is_valid_name("dash0-prod_1.a"));
    assert!(!is_valid_name("a/b"));
    assert!(!is_valid_name(""));
    assert!(!is_valid_name(&"a".repeat(65)));
}

#[test]
fn empty_filters_match_everything_and_dot_star_matches_by_prefix() {
    assert!(Filters::default().matches("api", "prod", "deployment.failed"));

    let filters = Filters {
        projects: vec!["api".into()],
        environments: vec![],
        event_types: vec!["deployment.*".into()],
    };

    assert!(filters.matches("api", "prod", "deployment.succeeded"));
    assert!(!filters.matches("web", "prod", "deployment.succeeded"));
    assert!(!filters.matches("api", "prod", "release.started"));
}

#[test]
fn the_definition_round_trips_through_the_event_log_shape() {
    let event = EventSinkEvent::Created {
        id: "id-1".into(),
        organisation: "acme".into(),
        name: "dash0".into(),
        definition: definition(),
        imported: false,
        created_by: "alice".into(),
        at: at(),
    };

    let json = serde_json::to_value(&event).unwrap();
    let back: EventSinkEvent = serde_json::from_value(json.clone()).unwrap();

    assert_eq!(back, event);
    assert_eq!(json["definition"]["credential"], "dash0-ingest");
}
