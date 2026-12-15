use sqlx::PgPool;
use uuid::Uuid;

use super::*;
use forest_domain::releases::projection_settings::MAX_REASON_BYTES;

fn operator() -> Actor {
    Actor::ServiceAccount {
        service_account_id: Uuid::new_v4(),
    }
}

fn shadow(generation: i64) -> Values {
    Values {
        generation: Some(generation),
        ..Values::default()
    }
}

async fn events(pool: PgPool) -> EventStore {
    let store = EventStore::new(pool);
    store.migrate().await.unwrap();
    store
}

async fn change(
    store: &EventStore,
    expected_revision: i64,
    values: Values,
    reason: &str,
    actor: &Actor,
    request_id: Option<String>,
) -> Result<Snapshot, ChangeError> {
    PgProjectionSettings::new(store.clone())
        .change(expected_revision, values, reason, actor, request_id)
        .await
}

async fn register(store: &EventStore, generation: i64, ready: bool) {
    sqlx::query(
        "INSERT INTO forest_release_projection_generation
             (generation, subscription_id, scan_complete, barrier_xid, barrier_position, ready_at)
         SELECT $1::bigint, 'test-' || $1::bigint::text, $2,
                CASE WHEN $2 THEN pg_current_xact_id() END, CASE WHEN $2 THEN 1 END,
                CASE WHEN $2 THEN clock_timestamp() END",
    )
    .bind(generation)
    .bind(ready)
    .execute(store.pool())
    .await
    .unwrap();
}

#[sqlx::test(migrations = "../forest-server/migrations")]
async fn only_the_first_writer_at_a_revision_appends_and_its_audit_survives_reload(pool: PgPool) {
    let store = events(pool).await;
    let startup = load(&store).await.unwrap();
    assert_eq!(startup.revision, 0);
    assert_eq!(
        startup.values,
        Values {
            generation: None,
            strong_reads: true,
            activate: false,
        }
    );

    let actor = operator();
    for invalid in [
        " \u{2003}\n ".to_string(),
        "é".repeat(MAX_REASON_BYTES / 2 + 1),
    ] {
        assert!(matches!(
            change(&store, 0, shadow(1), &invalid, &actor, None).await,
            Err(ChangeError::Invalid(_))
        ));
    }
    let started = Utc::now();
    let (left, right) = tokio::join!(
        change(
            &store,
            0,
            shadow(1),
            "  first\n",
            &actor,
            Some("left".into())
        ),
        change(
            &store,
            0,
            shadow(1),
            "\tsecond  ",
            &actor,
            Some("right".into())
        ),
    );
    let (winner, reason, request_id) = match (left, right) {
        (Ok(winner), Err(ChangeError::Conflict)) => (winner, "first", "left"),
        (Err(ChangeError::Conflict), Ok(winner)) => (winner, "second", "right"),
        outcomes => panic!("expected one winner and one conflict, got {outcomes:?}"),
    };
    assert_eq!(winner.revision, 1);
    assert_eq!(
        change(&store, 1, shadow(1), "same values", &actor, None)
            .await
            .unwrap(),
        winner
    );
    let reloaded = EventStore::new(store.pool().clone());
    assert_eq!(load(&reloaded).await.unwrap(), winner);
    let records = reloaded
        .read_stream(STREAM, StreamQuery::default())
        .await
        .unwrap();
    let [record] = records.as_slice() else {
        panic!("invalid, stale and identical changes must not produce audit events");
    };
    let audit: SettingsChanged = serde_json::from_value(record.data.clone()).unwrap();
    assert_eq!(audit.values, shadow(1));
    assert_eq!(audit.reason, reason);
    assert_eq!(audit.actor_id, actor.actor_id());
    assert_eq!(audit.actor_type, "service_account");
    assert_eq!(audit.request_id.as_deref(), Some(request_id));
    assert!((started..=Utc::now()).contains(&audit.changed_at));
}

#[sqlx::test(migrations = "../forest-server/migrations")]
async fn disabling_cannot_reuse_a_reserved_generation_even_if_it_never_started(pool: PgPool) {
    let store = events(pool).await;
    let actor = operator();
    register(&store, 8, false).await;
    for generation in [7, 8] {
        assert!(matches!(
            change(
                &store,
                0,
                shadow(generation),
                "below registered high-water",
                &actor,
                None
            )
            .await,
            Err(ChangeError::Invalid(_))
        ));
    }
    let reserved = change(&store, 0, shadow(9), "reserve", &actor, None)
        .await
        .unwrap();
    let off = change(
        &store,
        reserved.revision,
        Values::default(),
        "disable",
        &actor,
        None,
    )
    .await
    .unwrap();
    assert_eq!(off.revision, 2);
    assert_eq!(load(&store).await.unwrap(), off);
    assert!(matches!(
        change(&store, off.revision, shadow(9), "re-use", &actor, None).await,
        Err(ChangeError::Invalid(_))
    ));
    let next = change(&store, off.revision, shadow(10), "replace", &actor, None)
        .await
        .unwrap();
    assert_eq!(next.revision, 3);
    assert_eq!(load(&store).await.unwrap().values.generation, Some(10));
}

#[sqlx::test(migrations = "../forest-server/migrations")]
async fn activation_requires_the_selected_generation_to_have_crossed_its_barrier(pool: PgPool) {
    let store = events(pool).await;
    let actor = operator();
    register(&store, 5, true).await;
    let serve = Values {
        generation: Some(6),
        strong_reads: false,
        activate: true,
    };
    for values in [
        Values {
            activate: false,
            ..serve
        },
        Values {
            strong_reads: true,
            ..serve
        },
    ] {
        assert!(matches!(
            change(&store, 0, values, "unsafe initial mode", &actor, None).await,
            Err(ChangeError::Invalid(_))
        ));
    }
    let reserved = change(&store, 0, shadow(6), "start shadow", &actor, None)
        .await
        .unwrap();
    assert!(matches!(
        change(
            &store,
            reserved.revision,
            serve,
            "target missing",
            &actor,
            None
        )
        .await,
        Err(ChangeError::NotReady)
    ));
    register(&store, 6, false).await;
    assert!(matches!(
        change(
            &store,
            reserved.revision,
            serve,
            "target building",
            &actor,
            None
        )
        .await,
        Err(ChangeError::NotReady)
    ));
    assert_eq!(load(&store).await.unwrap(), reserved);
    sqlx::query(
        "UPDATE forest_release_projection_generation
         SET scan_complete = true, barrier_xid = pg_current_xact_id(), barrier_position = 1,
             ready_at = clock_timestamp()
         WHERE generation = 6",
    )
    .execute(store.pool())
    .await
    .unwrap();
    let active = change(
        &store,
        reserved.revision,
        serve,
        "target ready",
        &actor,
        None,
    )
    .await
    .unwrap();
    assert_eq!(active.revision, 2);
    assert_eq!(load(&store).await.unwrap().values, serve);
}

#[sqlx::test(migrations = "../forest-server/migrations")]
async fn a_well_typed_head_that_breaks_the_invariants_fails_like_an_unreadable_one(pool: PgPool) {
    let store = events(pool).await;
    let actor = operator();
    let reserved = change(&store, 0, shadow(2), "reserve", &actor, None)
        .await
        .unwrap();
    for (expected, values, highest) in [
        (reserved.revision, shadow(9), 2),
        (
            reserved.revision + 1,
            Values {
                activate: true,
                ..Values::default()
            },
            2,
        ),
    ] {
        EventStore::append(
            &store,
            STREAM,
            CATEGORY,
            ExpectedVersion::Exact(expected),
            &[Event::new(SettingsChanged {
                values,
                highest_generation: highest,
                reason: "corrupt".into(),
                actor_id: actor.actor_id(),
                actor_type: actor.actor_type().into(),
                request_id: None,
                changed_at: Utc::now(),
            })],
        )
        .await
        .unwrap();
        let error = load(&store).await.unwrap_err().to_string();
        assert!(
            error.starts_with("invalid projection settings at revision"),
            "{error}"
        );
        assert!(
            !error.contains("corrupt"),
            "audit text must not leak: {error}"
        );
        let mut tx = store.pool().begin().await.unwrap();
        lock(&mut tx).await.unwrap();
        assert!(load_locked(&mut tx).await.is_err());
    }
}
