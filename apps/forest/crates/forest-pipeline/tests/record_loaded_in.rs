//! `record_loaded_in`: appends events decided on an already-loaded root and projects them inline.

use std::sync::{
    Arc, Mutex,
    atomic::{AtomicU64, Ordering},
};

use forest_pipeline::{CommandPipeline, Outcome, PipelineError};
use mire::{Aggregate, EventData, EventStore, HandledEvent, TransactionalEventHandler};
use serde::{Deserialize, Serialize};
use sqlx::postgres::PgPoolOptions;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
enum Counted {
    Added(i64),
}

impl EventData for Counted {
    fn event_type(&self) -> &'static str {
        "counted"
    }
}

#[derive(Debug, Default, Clone, PartialEq, Eq)]
struct Counter {
    total: i64,
}

impl Aggregate for Counter {
    type Event = Counted;

    fn stream_category() -> &'static str {
        "forest-pipeline-test"
    }

    fn apply(&mut self, event: &Counted) {
        match event {
            Counted::Added(amount) => self.total += amount,
        }
    }
}

#[derive(Clone, Default)]
struct Projected(Arc<Mutex<Vec<(i64, Counted)>>>);

impl TransactionalEventHandler for Projected {
    type Aggregate = Counter;

    async fn handle(
        &self,
        event: HandledEvent<Counted>,
        _conn: &mut sqlx::PgConnection,
    ) -> anyhow::Result<()> {
        self.0
            .lock()
            .unwrap()
            .push((event.stream_version(), event.event.clone()));
        Ok(())
    }
}

fn unique_stream() -> String {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    format!(
        "test-{}-{}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    )
}

async fn store() -> EventStore {
    let url = std::env::var("DATABASE_URL").expect("DATABASE_URL points at the test database");
    let pool = PgPoolOptions::new()
        .max_connections(2)
        .connect(&url)
        .await
        .unwrap();
    let events = EventStore::new(pool);
    events.migrate().await.unwrap();
    events
}

fn pipeline(events: EventStore) -> CommandPipeline {
    CommandPipeline::new(events)
}

/// A pool that refuses connections: the no-op and refusal paths must not open a transaction or
/// load anything.
fn unconnected() -> CommandPipeline {
    let pool = PgPoolOptions::new()
        .acquire_timeout(std::time::Duration::from_millis(50))
        .connect_lazy("postgres://nobody:nothing@127.0.0.1:1/none")
        .unwrap();
    CommandPipeline::new(EventStore::new(pool))
}

#[tokio::test]
async fn an_empty_decision_is_unchanged_without_touching_the_store() {
    let pipeline = unconnected();
    let state = Counter { total: 7 };

    let outcome = pipeline
        .record_loaded_in(
            "test",
            &unique_stream(),
            None,
            state.clone(),
            3,
            Ok::<Vec<Counted>, &str>(vec![]),
            Projected::default(),
        )
        .await
        .unwrap();

    assert_eq!(outcome, Outcome::Unchanged(state));
}

#[tokio::test]
async fn a_refusal_comes_back_without_touching_the_store() {
    let pipeline = unconnected();
    let state = Counter { total: 7 };

    let outcome = pipeline
        .record_loaded_in(
            "test",
            &unique_stream(),
            None,
            state,
            3,
            Err::<Vec<Counted>, &str>("refused"),
            Projected::default(),
        )
        .await
        .unwrap();

    assert_eq!(outcome, Outcome::Refused("refused"));
}

#[tokio::test]
async fn recorded_events_append_at_the_loaded_version_and_project_inline() {
    let events = store().await;
    let pipeline = pipeline(events.clone());
    let id = unique_stream();
    let projected = Projected::default();

    pipeline
        .record::<Counter, &str>("seed", &id, None, |_| Ok(vec![Counted::Added(1)]))
        .await
        .unwrap();
    let loaded = events.load_or_default::<Counter>(&id).await.unwrap();
    assert_eq!((loaded.version, loaded.state.total), (1, 1));

    // The state passed is deliberately not the stored one: the call must use it instead of
    // hydrating the stream again.
    let outcome = pipeline
        .record_loaded_in(
            "recorded",
            &id,
            None,
            Counter { total: 40 },
            1,
            Ok::<Vec<Counted>, &str>(vec![Counted::Added(2), Counted::Added(3)]),
            projected.clone(),
        )
        .await
        .unwrap();

    assert_eq!(outcome, Outcome::Recorded(Counter { total: 45 }));
    let stored = events.load_or_default::<Counter>(&id).await.unwrap();
    assert_eq!((stored.version, stored.state.total), (3, 6));
    assert_eq!(
        projected.0.lock().unwrap().as_slice(),
        &[(2, Counted::Added(2)), (3, Counted::Added(3))]
    );
}

#[tokio::test]
async fn a_loaded_root_whose_version_has_moved_conflicts_without_appending() {
    let events = store().await;
    let pipeline = pipeline(events.clone());
    let id = unique_stream();

    pipeline
        .record::<Counter, &str>("seed", &id, None, |_| Ok(vec![Counted::Added(1)]))
        .await
        .unwrap();
    let loaded = events.load_or_default::<Counter>(&id).await.unwrap();
    pipeline
        .record::<Counter, &str>("other", &id, None, |_| Ok(vec![Counted::Added(10)]))
        .await
        .unwrap();

    let projected = Projected::default();
    let err = pipeline
        .record_loaded_in(
            "stale",
            &id,
            None,
            loaded.state,
            loaded.version,
            Ok::<Vec<Counted>, &str>(vec![Counted::Added(5)]),
            projected.clone(),
        )
        .await
        .unwrap_err();

    assert!(matches!(
        err,
        PipelineError::Store(mire::EventStoreError::ConcurrencyConflict { .. })
    ));
    assert!(projected.0.lock().unwrap().is_empty());
    let stored = events.load_or_default::<Counter>(&id).await.unwrap();
    assert_eq!((stored.version, stored.state.total), (2, 11));
}
