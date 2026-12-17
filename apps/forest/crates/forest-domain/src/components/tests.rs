use mire::{Aggregate, AggregateRoot, Command, EventData};
use uuid::Uuid;

use super::{BeginUpload, ComponentAggregate, ComponentCommand, ComponentEvent, VersionState};

const FIRST_UPLOAD: Uuid = Uuid::from_u128(1);
const SECOND_UPLOAD: Uuid = Uuid::from_u128(2);
const UNKNOWN_UPLOAD: Uuid = Uuid::from_u128(3);

fn new_root() -> AggregateRoot<ComponentAggregate> {
    AggregateRoot::new("acme/widget")
}

fn record(
    root: &mut AggregateRoot<ComponentAggregate>,
    command: ComponentCommand<'_>,
) -> anyhow::Result<()> {
    root.record_many(command.handle(&root.state)?);
    Ok(())
}

fn begin_upload(
    root: &mut AggregateRoot<ComponentAggregate>,
    version: &str,
    id: Uuid,
) -> anyhow::Result<Uuid> {
    let events = BeginUpload {
        organisation: "acme",
        name: "widget",
        version,
        new_id: || id,
    }
    .handle(&root.state)?;
    let Some(ComponentEvent::UploadStarted { upload_id, .. }) = events.last() else {
        panic!("begin_upload must end with UploadStarted");
    };
    let upload_id = *upload_id;
    root.record_many(events);
    Ok(upload_id)
}

fn publish_version(
    root: &mut AggregateRoot<ComponentAggregate>,
    upload_id: Uuid,
    require_manifest: bool,
) -> anyhow::Result<String> {
    let events = ComponentCommand::PublishVersion {
        upload_id,
        require_manifest,
    }
    .handle(&root.state)?;
    let [ComponentEvent::VersionPublished { version, .. }] = events.as_slice() else {
        panic!("publish_version must produce one VersionPublished event");
    };
    let version = version.clone();
    root.record_many(events);
    Ok(version)
}

fn unpublish_version(
    root: &mut AggregateRoot<ComponentAggregate>,
    version: &str,
    actor: &str,
    reason: Option<&str>,
) -> anyhow::Result<bool> {
    let events = ComponentCommand::UnpublishVersion {
        version,
        actor,
        reason,
    }
    .handle(&root.state)?;
    let recorded = !events.is_empty();
    root.record_many(events);
    Ok(recorded)
}

#[test]
fn begin_upload_records_event_and_returns_id() {
    let mut root = new_root();
    let id = begin_upload(&mut root, "1.0.0", FIRST_UPLOAD).unwrap();

    assert_eq!(root.state.organisation, "acme");
    assert_eq!(root.state.name, "widget");
    assert_eq!(
        root.state.versions.get("1.0.0"),
        Some(&VersionState::Uploading {
            upload_id: id,
            has_manifest: false
        })
    );
    assert_eq!(root.pending_count(), 1);
}

#[test]
fn begin_upload_rejects_already_published_version() {
    let mut root = new_root();
    let id = begin_upload(&mut root, "1.0.0", FIRST_UPLOAD).unwrap();
    publish_version(&mut root, id, false).unwrap();

    let pending_before = root.pending_count();
    let err = BeginUpload {
        organisation: "acme",
        name: "widget",
        version: "1.0.0",
        new_id: || panic!("a refused upload must not sample an ID"),
    }
    .handle(&root.state);
    assert!(err.is_err());
    assert!(err.unwrap_err().to_string().contains("already published"));
    assert_eq!(root.pending_count(), pending_before);
}

#[test]
fn begin_upload_aborts_inflight_for_same_version() {
    let mut root = new_root();
    let id1 = begin_upload(&mut root, "1.0.0", FIRST_UPLOAD).unwrap();

    let id2 = begin_upload(&mut root, "1.0.0", SECOND_UPLOAD).unwrap();

    assert_ne!(id1, id2);
    assert_eq!(
        root.state.versions.get("1.0.0"),
        Some(&VersionState::Uploading {
            upload_id: id2,
            has_manifest: false
        })
    );
    assert_eq!(root.pending_count(), 3);
    assert!(matches!(
        root.take_pending().as_slice(),
        [ComponentEvent::UploadStarted { upload_id: original, .. },
         ComponentEvent::UploadAborted { upload_id: aborted, reason },
         ComponentEvent::UploadStarted { upload_id: replacement, .. }]
            if *original == id1 && *aborted == id1 && *replacement == id2
                && reason == "superseded by new upload"
    ));
}

#[test]
fn upload_file_validates_active_upload() {
    let mut root = new_root();
    let id = begin_upload(&mut root, "1.0.0", FIRST_UPLOAD).unwrap();

    record(
        &mut root,
        ComponentCommand::UploadFile {
            upload_id: id,
            file_path: "deployment.yaml",
        },
    )
    .unwrap();
    assert_eq!(root.pending_count(), 2);

    let bogus = UNKNOWN_UPLOAD;
    let err = record(
        &mut root,
        ComponentCommand::UploadFile {
            upload_id: bogus,
            file_path: "file.txt",
        },
    );
    assert!(err.is_err());
    assert!(err.unwrap_err().to_string().contains("not active"));
}

#[test]
fn upload_file_rejects_after_publish() {
    let mut root = new_root();
    let id = begin_upload(&mut root, "1.0.0", FIRST_UPLOAD).unwrap();
    publish_version(&mut root, id, false).unwrap();

    let err = record(
        &mut root,
        ComponentCommand::UploadFile {
            upload_id: id,
            file_path: "file.txt",
        },
    );
    assert!(err.is_err());
}

#[test]
fn publish_version_transitions_to_published() {
    let mut root = new_root();
    let id = begin_upload(&mut root, "2.0.0", FIRST_UPLOAD).unwrap();
    record(
        &mut root,
        ComponentCommand::UploadFile {
            upload_id: id,
            file_path: "app.yaml",
        },
    )
    .unwrap();

    let version = publish_version(&mut root, id, false).unwrap();
    assert_eq!(version, "2.0.0");
    assert_eq!(
        root.state.versions.get("2.0.0"),
        Some(&VersionState::Published)
    );
}

#[test]
fn publish_rejects_unknown_upload() {
    let mut root = new_root();
    let bogus = UNKNOWN_UPLOAD;
    let err = publish_version(&mut root, bogus, false);
    assert!(err.is_err());
    assert!(err.unwrap_err().to_string().contains("not active"));
}

#[test]
fn multiple_versions_coexist() {
    let mut root = new_root();
    let id1 = begin_upload(&mut root, "1.0.0", FIRST_UPLOAD).unwrap();
    publish_version(&mut root, id1, false).unwrap();

    let id2 = begin_upload(&mut root, "2.0.0", SECOND_UPLOAD).unwrap();

    assert_eq!(
        root.state.versions.get("1.0.0"),
        Some(&VersionState::Published)
    );
    assert_eq!(
        root.state.versions.get("2.0.0"),
        Some(&VersionState::Uploading {
            upload_id: id2,
            has_manifest: false
        })
    );
}

#[test]
fn event_data_serde_roundtrip() {
    let events = vec![
        ComponentEvent::UploadStarted {
            upload_id: FIRST_UPLOAD,
            version: "1.0.0".into(),
            organisation: "acme".into(),
            name: "widget".into(),
        },
        ComponentEvent::FileUploaded {
            upload_id: FIRST_UPLOAD,
            file_path: "deploy.yaml".into(),
        },
        ComponentEvent::VersionPublished {
            upload_id: FIRST_UPLOAD,
            version: "1.0.0".into(),
        },
        ComponentEvent::UploadAborted {
            upload_id: FIRST_UPLOAD,
            reason: "superseded".into(),
        },
    ];

    for event in &events {
        let json = serde_json::to_value(event).unwrap();
        let back: ComponentEvent = serde_json::from_value(json).unwrap();
        assert_eq!(event.event_type(), back.event_type());
    }
}

#[test]
fn hydrate_replays_full_lifecycle() {
    let mut root = new_root();
    let id1 = begin_upload(&mut root, "1.0.0", FIRST_UPLOAD).unwrap();
    record(
        &mut root,
        ComponentCommand::UploadFile {
            upload_id: id1,
            file_path: "a.yaml",
        },
    )
    .unwrap();
    publish_version(&mut root, id1, false).unwrap();
    let id2 = begin_upload(&mut root, "2.0.0", SECOND_UPLOAD).unwrap();

    let events: Vec<_> = root
        .take_pending()
        .into_iter()
        .enumerate()
        .map(|(i, e)| mire::RecordedEvent {
            global_position: i as i64 + 1,
            stream_id: "component-acme/widget".into(),
            stream_version: i as i64 + 1,
            event_type: e.event_type().into(),
            data: serde_json::to_value(&e).unwrap(),
            metadata: serde_json::json!({}),
            transaction_id: (i as i64 + 1) as u64,
            created_at: chrono::DateTime::UNIX_EPOCH,
        })
        .collect();

    let replayed = AggregateRoot::<ComponentAggregate>::hydrate(
        "component-acme/widget".into(),
        &events,
        events.len() as i64,
    )
    .expect("valid contiguous event history");

    assert_eq!(replayed.state.organisation, "acme");
    assert_eq!(replayed.state.name, "widget");
    assert_eq!(
        replayed.state.versions.get("1.0.0"),
        Some(&VersionState::Published)
    );
    assert_eq!(
        replayed.state.versions.get("2.0.0"),
        Some(&VersionState::Uploading {
            upload_id: id2,
            has_manifest: false
        })
    );
}

#[test]
fn abort_removes_inflight_version() {
    let mut root = new_root();
    let id = begin_upload(&mut root, "1.0.0", FIRST_UPLOAD).unwrap();

    root.record(ComponentEvent::UploadAborted {
        upload_id: id,
        reason: "cancelled by user".into(),
    });

    assert!(!root.state.versions.contains_key("1.0.0"));
}

#[test]
fn abort_does_not_affect_other_versions() {
    let mut root = new_root();
    let id1 = begin_upload(&mut root, "1.0.0", FIRST_UPLOAD).unwrap();
    let id2 = begin_upload(&mut root, "2.0.0", SECOND_UPLOAD).unwrap();

    root.record(ComponentEvent::UploadAborted {
        upload_id: id1,
        reason: "cancelled".into(),
    });

    assert!(!root.state.versions.contains_key("1.0.0"));
    assert_eq!(
        root.state.versions.get("2.0.0"),
        Some(&VersionState::Uploading {
            upload_id: id2,
            has_manifest: false
        })
    );
}

#[test]
fn stream_category_is_component() {
    assert_eq!(ComponentAggregate::stream_category(), "component");
}

#[test]
fn record_manifest_flips_has_manifest_flag() {
    let mut root = new_root();
    let id = begin_upload(&mut root, "1.0.0", FIRST_UPLOAD).unwrap();

    assert_eq!(
        root.state.versions.get("1.0.0"),
        Some(&VersionState::Uploading {
            upload_id: id,
            has_manifest: false,
        })
    );

    record(
        &mut root,
        ComponentCommand::RecordManifest { upload_id: id },
    )
    .unwrap();

    assert_eq!(
        root.state.versions.get("1.0.0"),
        Some(&VersionState::Uploading {
            upload_id: id,
            has_manifest: true,
        })
    );
}

#[test]
fn record_manifest_rejects_unknown_upload() {
    let mut root = new_root();
    let _id = begin_upload(&mut root, "1.0.0", FIRST_UPLOAD).unwrap();

    let bogus = UNKNOWN_UPLOAD;
    let err = record(
        &mut root,
        ComponentCommand::RecordManifest { upload_id: bogus },
    );
    assert!(err.is_err());
    assert!(err.unwrap_err().to_string().contains("not active"));
}

#[test]
fn record_manifest_rejects_after_publish() {
    let mut root = new_root();
    let id = begin_upload(&mut root, "1.0.0", FIRST_UPLOAD).unwrap();
    publish_version(&mut root, id, false).unwrap();

    let err = record(
        &mut root,
        ComponentCommand::RecordManifest { upload_id: id },
    );
    assert!(err.is_err());
    assert!(err.unwrap_err().to_string().contains("not active"));
}

#[test]
fn record_manifest_idempotent_on_repeat() {
    let mut root = new_root();
    let id = begin_upload(&mut root, "1.0.0", FIRST_UPLOAD).unwrap();

    record(
        &mut root,
        ComponentCommand::RecordManifest { upload_id: id },
    )
    .unwrap();
    record(
        &mut root,
        ComponentCommand::RecordManifest { upload_id: id },
    )
    .unwrap();
    assert_eq!(root.pending_count(), 3);

    assert_eq!(
        root.state.versions.get("1.0.0"),
        Some(&VersionState::Uploading {
            upload_id: id,
            has_manifest: true,
        })
    );
}

#[test]
fn manifest_recorded_event_serde_roundtrip() {
    let event = ComponentEvent::ManifestRecorded {
        upload_id: FIRST_UPLOAD,
    };
    let json = serde_json::to_value(&event).unwrap();
    let back: ComponentEvent = serde_json::from_value(json).unwrap();
    assert_eq!(event.event_type(), back.event_type());
    assert_eq!(event.event_type(), "component.manifest_recorded");
}

#[test]
fn hydrate_replays_manifest_state() {
    let mut root = new_root();
    let id = begin_upload(&mut root, "1.0.0", FIRST_UPLOAD).unwrap();
    record(
        &mut root,
        ComponentCommand::UploadFile {
            upload_id: id,
            file_path: "deploy.yaml",
        },
    )
    .unwrap();
    record(
        &mut root,
        ComponentCommand::RecordManifest { upload_id: id },
    )
    .unwrap();

    let events: Vec<_> = root
        .take_pending()
        .into_iter()
        .enumerate()
        .map(|(i, e)| mire::RecordedEvent {
            global_position: i as i64 + 1,
            stream_id: "component-acme/widget".into(),
            stream_version: i as i64 + 1,
            event_type: e.event_type().into(),
            data: serde_json::to_value(&e).unwrap(),
            metadata: serde_json::json!({}),
            transaction_id: (i as i64 + 1) as u64,
            created_at: chrono::DateTime::UNIX_EPOCH,
        })
        .collect();

    let replayed = AggregateRoot::<ComponentAggregate>::hydrate(
        "component-acme/widget".into(),
        &events,
        events.len() as i64,
    )
    .expect("valid contiguous event history");

    assert_eq!(
        replayed.state.versions.get("1.0.0"),
        Some(&VersionState::Uploading {
            upload_id: id,
            has_manifest: true,
        })
    );
}

#[test]
fn abort_upload_removes_inflight() {
    let mut root = new_root();
    let id = begin_upload(&mut root, "1.0.0", FIRST_UPLOAD).unwrap();

    record(
        &mut root,
        ComponentCommand::AbortUpload {
            upload_id: id,
            reason: "ctrl-c",
        },
    )
    .unwrap();

    assert!(!root.state.versions.contains_key("1.0.0"));
}

#[test]
fn abort_upload_is_noop_for_unknown_id() {
    let mut root = new_root();
    let _id = begin_upload(&mut root, "1.0.0", FIRST_UPLOAD).unwrap();
    let pending_before = root.pending_count();

    let bogus = UNKNOWN_UPLOAD;
    record(
        &mut root,
        ComponentCommand::AbortUpload {
            upload_id: bogus,
            reason: "no such upload",
        },
    )
    .unwrap();

    assert_eq!(root.pending_count(), pending_before);
    assert!(matches!(
        root.state.versions.get("1.0.0"),
        Some(VersionState::Uploading { .. })
    ));
}

#[test]
fn abort_upload_is_noop_after_publish() {
    let mut root = new_root();
    let id = begin_upload(&mut root, "1.0.0", FIRST_UPLOAD).unwrap();
    publish_version(&mut root, id, false).unwrap();
    let pending_before = root.pending_count();

    record(
        &mut root,
        ComponentCommand::AbortUpload {
            upload_id: id,
            reason: "too late",
        },
    )
    .unwrap();

    assert_eq!(root.pending_count(), pending_before);
    assert_eq!(
        root.state.versions.get("1.0.0"),
        Some(&VersionState::Published)
    );
}

#[test]
fn abort_upload_then_rebegin_succeeds_without_supersede_event() {
    let mut root = new_root();
    let id1 = begin_upload(&mut root, "1.0.0", FIRST_UPLOAD).unwrap();
    record(
        &mut root,
        ComponentCommand::AbortUpload {
            upload_id: id1,
            reason: "client crashed",
        },
    )
    .unwrap();

    let pending_before = root.pending_count();
    let id2 = begin_upload(&mut root, "1.0.0", SECOND_UPLOAD).unwrap();

    assert_eq!(root.pending_count(), pending_before + 1);
    assert_ne!(id1, id2);
    assert_eq!(
        root.state.versions.get("1.0.0"),
        Some(&VersionState::Uploading {
            upload_id: id2,
            has_manifest: false,
        })
    );
}

#[test]
fn publish_version_rejects_when_manifest_required_but_missing() {
    let mut root = new_root();
    let id = begin_upload(&mut root, "1.0.0", FIRST_UPLOAD).unwrap();
    record(
        &mut root,
        ComponentCommand::UploadFile {
            upload_id: id,
            file_path: "binary.bin",
        },
    )
    .unwrap();

    let err = publish_version(&mut root, id, true);
    assert!(err.is_err());
    let msg = err.unwrap_err().to_string();
    assert!(
        msg.contains("no manifest recorded"),
        "expected 'no manifest recorded' in: {msg}"
    );

    assert!(matches!(
        root.state.versions.get("1.0.0"),
        Some(VersionState::Uploading {
            has_manifest: false,
            ..
        })
    ));
}

#[test]
fn publish_version_succeeds_when_manifest_required_and_present() {
    let mut root = new_root();
    let id = begin_upload(&mut root, "1.0.0", FIRST_UPLOAD).unwrap();
    record(
        &mut root,
        ComponentCommand::RecordManifest { upload_id: id },
    )
    .unwrap();

    let version = publish_version(&mut root, id, true).unwrap();
    assert_eq!(version, "1.0.0");
    assert_eq!(
        root.state.versions.get("1.0.0"),
        Some(&VersionState::Published)
    );
}

#[test]
fn publish_version_succeeds_when_manifest_not_required_and_absent() {
    let mut root = new_root();
    let id = begin_upload(&mut root, "1.0.0", FIRST_UPLOAD).unwrap();
    record(
        &mut root,
        ComponentCommand::UploadFile {
            upload_id: id,
            file_path: "schema.cue",
        },
    )
    .unwrap();

    let version = publish_version(&mut root, id, false).unwrap();
    assert_eq!(version, "1.0.0");
    assert_eq!(
        root.state.versions.get("1.0.0"),
        Some(&VersionState::Published)
    );
}

#[test]
fn publish_version_error_does_not_record_event() {
    let mut root = new_root();
    let id = begin_upload(&mut root, "1.0.0", FIRST_UPLOAD).unwrap();
    let pending_before = root.pending_count();

    let _ = publish_version(&mut root, id, true);

    assert_eq!(root.pending_count(), pending_before);
    record(
        &mut root,
        ComponentCommand::RecordManifest { upload_id: id },
    )
    .unwrap();
    publish_version(&mut root, id, true).unwrap();
    assert_eq!(
        root.state.versions.get("1.0.0"),
        Some(&VersionState::Published)
    );
}

#[test]
fn unpublish_transitions_published_to_unpublished() {
    let mut root = new_root();
    let id = begin_upload(&mut root, "1.0.0", FIRST_UPLOAD).unwrap();
    publish_version(&mut root, id, false).unwrap();

    let recorded = unpublish_version(&mut root, "1.0.0", "user:alice", Some("oops")).unwrap();
    assert!(recorded);
    assert_eq!(
        root.state.versions.get("1.0.0"),
        Some(&VersionState::Unpublished)
    );
}

#[test]
fn unpublish_is_idempotent_on_already_unpublished() {
    let mut root = new_root();
    let id = begin_upload(&mut root, "1.0.0", FIRST_UPLOAD).unwrap();
    publish_version(&mut root, id, false).unwrap();
    unpublish_version(&mut root, "1.0.0", "user:alice", None).unwrap();

    let pending_before = root.pending_count();
    let recorded = unpublish_version(&mut root, "1.0.0", "user:alice", None).unwrap();
    assert!(!recorded, "second unpublish must be a no-op");
    assert_eq!(root.pending_count(), pending_before);
}

#[test]
fn unpublish_rejects_in_flight_uploads() {
    let mut root = new_root();
    let _id = begin_upload(&mut root, "1.0.0", FIRST_UPLOAD).unwrap();

    let err = unpublish_version(&mut root, "1.0.0", "user:alice", None);
    assert!(err.is_err());
    let msg = err.unwrap_err().to_string();
    assert!(
        msg.contains("in-flight"),
        "expected 'in-flight' hint in: {msg}"
    );
}

#[test]
fn unpublish_rejects_unknown_version() {
    let mut root = new_root();
    let _id = begin_upload(&mut root, "1.0.0", FIRST_UPLOAD).unwrap();

    let err = unpublish_version(&mut root, "9.9.9", "user:alice", None);
    assert!(err.is_err());
    assert!(err.unwrap_err().to_string().contains("not found"));
}

#[test]
fn republish_after_unpublish_is_allowed() {
    let mut root = new_root();
    let id1 = begin_upload(&mut root, "1.0.0", FIRST_UPLOAD).unwrap();
    publish_version(&mut root, id1, false).unwrap();
    unpublish_version(&mut root, "1.0.0", "user:alice", None).unwrap();

    let id2 = begin_upload(&mut root, "1.0.0", SECOND_UPLOAD).unwrap();
    assert_ne!(id1, id2);
    record(
        &mut root,
        ComponentCommand::RecordManifest { upload_id: id2 },
    )
    .unwrap();
    publish_version(&mut root, id2, true).unwrap();

    assert_eq!(
        root.state.versions.get("1.0.0"),
        Some(&VersionState::Published)
    );
}

#[test]
fn unpublish_event_replays_correctly() {
    let mut root = new_root();
    let id = begin_upload(&mut root, "1.0.0", FIRST_UPLOAD).unwrap();
    publish_version(&mut root, id, false).unwrap();
    unpublish_version(&mut root, "1.0.0", "user:alice", Some("ghost")).unwrap();

    let events: Vec<_> = root
        .take_pending()
        .into_iter()
        .enumerate()
        .map(|(i, e)| mire::RecordedEvent {
            global_position: i as i64 + 1,
            stream_id: "component-acme/widget".into(),
            stream_version: i as i64 + 1,
            event_type: e.event_type().into(),
            data: serde_json::to_value(&e).unwrap(),
            metadata: serde_json::json!({}),
            transaction_id: (i as i64 + 1) as u64,
            created_at: chrono::DateTime::UNIX_EPOCH,
        })
        .collect();

    let replayed = AggregateRoot::<ComponentAggregate>::hydrate(
        "component-acme/widget".into(),
        &events,
        events.len() as i64,
    )
    .expect("valid contiguous event history");

    assert_eq!(
        replayed.state.versions.get("1.0.0"),
        Some(&VersionState::Unpublished)
    );
}

#[test]
fn unpublished_event_serde_roundtrip() {
    let event = ComponentEvent::VersionUnpublished {
        version: "1.0.0".into(),
        actor: "user:alice".into(),
        reason: Some("zombie cleanup".into()),
    };
    let json = serde_json::to_value(&event).unwrap();
    let back: ComponentEvent = serde_json::from_value(json).unwrap();
    assert_eq!(event.event_type(), back.event_type());
    assert_eq!(event.event_type(), "component.version_unpublished");
}

#[test]
fn unpublished_event_without_reason() {
    let event = ComponentEvent::VersionUnpublished {
        version: "1.0.0".into(),
        actor: "user:alice".into(),
        reason: None,
    };
    let json = serde_json::to_value(&event).unwrap();
    let back: ComponentEvent = serde_json::from_value(json).unwrap();
    if let ComponentEvent::VersionUnpublished { reason, .. } = back {
        assert!(reason.is_none());
    } else {
        panic!("variant changed");
    }
}

#[test]
fn manifest_flag_resets_on_upload_supersede() {
    let mut root = new_root();
    let id1 = begin_upload(&mut root, "1.0.0", FIRST_UPLOAD).unwrap();
    record(
        &mut root,
        ComponentCommand::RecordManifest { upload_id: id1 },
    )
    .unwrap();

    let id2 = begin_upload(&mut root, "1.0.0", SECOND_UPLOAD).unwrap();

    assert_ne!(id1, id2);
    assert_eq!(
        root.state.versions.get("1.0.0"),
        Some(&VersionState::Uploading {
            upload_id: id2,
            has_manifest: false,
        })
    );
}
