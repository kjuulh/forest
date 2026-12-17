use forest_domain::apps::{AppAggregate, AppEvent};
use forest_pipeline::{CommandPipeline, Outcome, PipelineError};
use mire::{EventStore, EventStoreError, HandledEvent, TransactionalEventHandler};
use sqlx::{PgConnection, PgPool};
use tokio::sync::oneshot;

struct Rows {
    fail: bool,
}

impl TransactionalEventHandler for Rows {
    type Aggregate = AppAggregate;

    async fn handle(
        &self,
        _: HandledEvent<AppEvent>,
        conn: &mut PgConnection,
    ) -> anyhow::Result<()> {
        sqlx::query("INSERT INTO projected VALUES (true)")
            .execute(conn)
            .await?;
        anyhow::ensure!(!self.fail, "projection refused after its write");
        Ok(())
    }
}

async fn pipeline(pool: &PgPool) -> CommandPipeline {
    let store = EventStore::new(pool.clone());
    store.migrate().await.unwrap();
    CommandPipeline::new(store)
}

#[sqlx::test(migrations = false)]
async fn empty_and_refused_decisions_do_not_prepare_a_projection(pool: PgPool) {
    let pipeline = pipeline(&pool).await;
    for (name, decision) in [("empty", Ok(vec![])), ("refused", Err("refused"))] {
        let outcome = pipeline
            .record_in_with::<AppAggregate, _, Rows>(
                "app_test",
                name,
                None,
                |_| decision,
                || panic!("a decision without events must not prepare a projection"),
            )
            .await
            .unwrap();
        match (name, outcome) {
            ("empty", Outcome::Unchanged(_)) | ("refused", Outcome::Refused("refused")) => {}
            _ => panic!("decision outcome changed"),
        }
        assert_eq!(
            pipeline
                .store()
                .load_or_default::<AppAggregate>(name)
                .await
                .unwrap()
                .version,
            0
        );
    }
}

#[sqlx::test(migrations = false)]
async fn prepared_projection_and_event_roll_back_together(pool: PgPool) {
    let pipeline = pipeline(&pool).await;
    sqlx::query("CREATE TABLE projected (suspended BOOLEAN NOT NULL)")
        .execute(&pool)
        .await
        .unwrap();
    for fail in [true, false] {
        let result = pipeline
            .record_in_with(
                "app_test",
                "app",
                None,
                |_| Ok::<_, ()>(vec![AppEvent::Suspended]),
                || Rows { fail },
            )
            .await;
        if fail {
            assert!(matches!(result, Err(PipelineError::Project(_))));
        } else {
            assert!(matches!(result, Ok(Outcome::Recorded(_))));
        }
        let hydrated = pipeline
            .store()
            .load_or_default::<AppAggregate>("app")
            .await
            .unwrap();
        let projected: Option<bool> = sqlx::query_scalar("SELECT suspended FROM projected")
            .fetch_optional(&pool)
            .await
            .unwrap();
        assert_eq!(hydrated.version, i64::from(!fail));
        assert_eq!(hydrated.state.suspended, !fail);
        assert_eq!(projected, (!fail).then_some(true));
    }
}

#[sqlx::test(migrations = false)]
async fn stale_decision_cannot_append_or_project_over_a_competing_write(pool: PgPool) {
    let pipeline = pipeline(&pool).await;
    sqlx::query("CREATE TABLE projected (suspended BOOLEAN NOT NULL)")
        .execute(&pool)
        .await
        .unwrap();
    let store = pipeline.store();
    let mut winner = store.load_or_default::<AppAggregate>("app").await.unwrap();
    winner.record(AppEvent::Suspended);
    store.save(&mut winner).await.unwrap();

    let mut concurrent = store.begin_transaction().await.unwrap();
    winner.record(AppEvent::Unsuspended);
    concurrent.save(&mut winner).await.unwrap();

    // Hold the competing commit until the stale write has decided on the previous version.
    let (decided, ready) = oneshot::channel();
    let stale = pipeline.record_in_with(
        "app_test",
        "app",
        None,
        |root| {
            assert_eq!(root.version, 1);
            Ok::<_, ()>(vec![AppEvent::Deleted])
        },
        || {
            decided.send(()).unwrap();
            Rows { fail: false }
        },
    );
    let commit = async {
        ready.await.unwrap();
        concurrent.commit().await.unwrap();
    };
    let (result, ()) = tokio::time::timeout(std::time::Duration::from_secs(5), async {
        tokio::join!(stale, commit)
    })
    .await
    .expect("stale writer must not block hydration behind the competing transaction");

    assert!(matches!(
        result,
        Err(PipelineError::Store(
            EventStoreError::ConcurrencyConflict { .. }
        ))
    ));
    let hydrated = store.load_or_default::<AppAggregate>("app").await.unwrap();
    assert_eq!(hydrated.version, 2);
    assert!(!hydrated.state.suspended);
    let writes: i64 = sqlx::query_scalar("SELECT count(*) FROM projected")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(writes, 0);
}
