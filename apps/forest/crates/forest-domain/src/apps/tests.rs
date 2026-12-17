use super::*;
use mire::{AggregateRoot, Command, EventData};

const APP_ID: Uuid = Uuid::from_u128(1);
const ORG_ID: Uuid = Uuid::from_u128(2);
const USER_ID: Uuid = Uuid::from_u128(3);
const TOKEN_ID: Uuid = Uuid::from_u128(4);

fn refused_id() -> Uuid {
    panic!("a refused command must not allocate an id")
}

fn new_root() -> AggregateRoot<AppAggregate> {
    AggregateRoot::new("org123/my-app")
}

fn default_params() -> CreateAppParams {
    CreateAppParams {
        organisation_id: ORG_ID,
        name: "my-app".into(),
        description: Some("Test app".into()),
        permissions: serde_json::json!(["read", "write"]),
        created_by: USER_ID,
    }
}

fn record(root: &mut AggregateRoot<AppAggregate>, command: AppCommand) -> anyhow::Result<()> {
    root.record_many(command.handle(&root.state)?);
    Ok(())
}

fn create(root: &mut AggregateRoot<AppAggregate>) -> anyhow::Result<Uuid> {
    record(
        root,
        AppCommand::Create {
            new_id: || APP_ID,
            params: default_params(),
        },
    )?;
    Ok(APP_ID)
}

fn create_token(root: &mut AggregateRoot<AppAggregate>, name: &str) -> anyhow::Result<Uuid> {
    record(
        root,
        AppCommand::CreateToken {
            new_id: || TOKEN_ID,
            name: name.into(),
            expires_at: None,
        },
    )?;
    Ok(TOKEN_ID)
}

#[test]
fn create_app_records_event() {
    let mut root = new_root();
    let id = create(&mut root).unwrap();
    assert_eq!(root.state.status, AppStatus::Active);
    assert_eq!(root.state.app_id, Some(id));
    assert_eq!(root.state.name, "my-app");
    assert!(!root.state.suspended);
    assert_eq!(root.pending_count(), 1);
}

#[test]
fn create_rejects_duplicate() {
    let mut root = new_root();
    create(&mut root).unwrap();
    let duplicate = || AppCommand::Create {
        new_id: refused_id,
        params: default_params(),
    };
    assert_eq!(
        duplicate().handle(&root.state).unwrap_err().to_string(),
        "app 'my-app' already exists"
    );

    record(&mut root, AppCommand::Delete).unwrap();
    assert_eq!(
        duplicate().handle(&root.state).unwrap_err().to_string(),
        "app 'my-app' has been deleted"
    );
}

#[test]
fn suspend_and_unsuspend() {
    let mut root = new_root();
    create(&mut root).unwrap();

    record(&mut root, AppCommand::SetSuspended(true)).unwrap();
    assert!(root.state.suspended);

    record(&mut root, AppCommand::SetSuspended(false)).unwrap();
    assert!(!root.state.suspended);
}

#[test]
fn suspend_is_idempotent() {
    let mut root = new_root();
    create(&mut root).unwrap();
    record(&mut root, AppCommand::SetSuspended(true)).unwrap();
    let count_before = root.pending_count();
    record(&mut root, AppCommand::SetSuspended(true)).unwrap();
    assert_eq!(root.pending_count(), count_before);
}

#[test]
fn delete_transitions() {
    let mut root = new_root();
    create(&mut root).unwrap();
    record(&mut root, AppCommand::Delete).unwrap();
    assert_eq!(root.state.status, AppStatus::Deleted);
}

#[test]
fn delete_rejects_non_existent() {
    let mut root = new_root();
    assert!(record(&mut root, AppCommand::Delete).is_err());
}

#[test]
fn create_token_tracks_id() {
    let mut root = new_root();
    create(&mut root).unwrap();
    let tid = create_token(&mut root, "ci-token").unwrap();
    assert!(root.state.token_ids.contains(&tid));
}

#[test]
fn create_token_rejects_suspended() {
    let mut root = new_root();
    let mint = || AppCommand::CreateToken {
        new_id: refused_id,
        name: "x".into(),
        expires_at: None,
    };
    assert_eq!(
        mint().handle(&root.state).unwrap_err().to_string(),
        "app does not exist"
    );

    create(&mut root).unwrap();
    record(&mut root, AppCommand::SetSuspended(true)).unwrap();
    assert_eq!(
        mint().handle(&root.state).unwrap_err().to_string(),
        "cannot create token for suspended app"
    );

    record(&mut root, AppCommand::Delete).unwrap();
    assert_eq!(
        mint().handle(&root.state).unwrap_err().to_string(),
        "app has been deleted"
    );
}

#[test]
fn revoke_token_removes_id() {
    let mut root = new_root();
    create(&mut root).unwrap();
    let tid = create_token(&mut root, "ci-token").unwrap();
    record(&mut root, AppCommand::RevokeToken(tid)).unwrap();
    assert!(!root.state.token_ids.contains(&tid));
}

#[test]
fn hydrate_full_lifecycle() {
    let mut root = new_root();
    let app_id = create(&mut root).unwrap();
    let tid = create_token(&mut root, "tok").unwrap();
    record(&mut root, AppCommand::SetSuspended(true)).unwrap();
    record(&mut root, AppCommand::RevokeToken(tid)).unwrap();
    record(&mut root, AppCommand::SetSuspended(false)).unwrap();
    record(&mut root, AppCommand::Delete).unwrap();

    let events: Vec<_> = root
        .take_pending()
        .into_iter()
        .enumerate()
        .map(|(i, e)| mire::RecordedEvent {
            global_position: i as i64 + 1,
            stream_id: "app-org123/my-app".into(),
            stream_version: i as i64 + 1,
            event_type: e.event_type().into(),
            data: serde_json::to_value(&e).unwrap(),
            metadata: serde_json::json!({}),
            transaction_id: (i as i64 + 1) as u64,
            created_at: chrono::DateTime::UNIX_EPOCH,
        })
        .collect();

    assert_eq!(events.len(), 6);

    let replayed = AggregateRoot::<AppAggregate>::hydrate(
        "app-org123/my-app".into(),
        &events,
        events.len() as i64,
    )
    .expect("valid contiguous event history");

    assert_eq!(replayed.state.status, AppStatus::Deleted);
    assert_eq!(replayed.state.app_id, Some(app_id));
    assert!(!replayed.state.suspended);
    assert!(replayed.state.token_ids.is_empty());
}

#[test]
fn event_serde_roundtrip() {
    let events = vec![
        AppEvent::Created {
            app_id: APP_ID,
            organisation_id: ORG_ID,
            name: "test".into(),
            description: None,
            permissions: serde_json::json!([]),
            created_by: USER_ID,
        },
        AppEvent::Suspended,
        AppEvent::Unsuspended,
        AppEvent::TokenCreated {
            token_id: TOKEN_ID,
            name: "ci".into(),
            expires_at: None,
        },
        AppEvent::TokenRevoked { token_id: TOKEN_ID },
        AppEvent::Deleted,
    ];

    for event in &events {
        let json = serde_json::to_value(event).unwrap();
        let back: AppEvent = serde_json::from_value(json).unwrap();
        assert_eq!(event.event_type(), back.event_type());
    }
}
