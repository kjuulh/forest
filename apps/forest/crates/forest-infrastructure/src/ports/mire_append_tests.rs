use mire::StreamQuery;
use serde_json::json;
use sqlx::PgPool;

use super::*;

const CATEGORY: &str = "forest-outbox-test";

async fn store() -> EventStore {
    let url = std::env::var("DATABASE_URL").expect("DATABASE_URL points at the dev database");
    let events = EventStore::new(PgPool::connect(&url).await.unwrap());
    events.migrate().await.unwrap();
    events
}

struct Stream {
    name: String,
    partition: String,
}

impl Stream {
    fn new() -> Self {
        Self {
            name: format!("forest-outbox-test/{}", Uuid::now_v7()),
            partition: format!("project/{}", Uuid::now_v7()),
        }
    }

    fn address(&self) -> StreamAddress<'_> {
        StreamAddress {
            partition: &self.partition,
            stream: &self.name,
            category: CATEGORY,
        }
    }
}

struct Batch {
    ids: Vec<Uuid>,
    payloads: Vec<serde_json::Value>,
}

impl Batch {
    fn new(n: usize) -> Self {
        let ids: Vec<Uuid> = (0..n).map(|_| Uuid::now_v7()).collect();
        let payloads = ids.iter().map(|id| json!({ "n": id })).collect();
        Self { ids, payloads }
    }

    fn events(&self) -> Vec<AppendEvent<'_>> {
        self.ids
            .iter()
            .zip(&self.payloads)
            .map(|(id, payload)| AppendEvent {
                id: *id,
                event_type: "Noted",
                payload,
            })
            .collect()
    }
}

async fn recorded_ids(events: &EventStore, stream: &Stream) -> Vec<Uuid> {
    events
        .read_stream_all(&stream.name, 0)
        .await
        .unwrap()
        .iter()
        .map(|event| event.metadata[EVENT_ID].as_str().unwrap().parse().unwrap())
        .collect()
}

async fn append(
    mire: &MireAppend,
    stream: &Stream,
    at: i64,
    events: &[AppendEvent<'_>],
) -> AppendOutcome {
    mire.append(stream.address(), at, events).await.unwrap()
}

#[tokio::test]
async fn an_append_records_each_event_under_its_id_in_order() {
    let events = store().await;
    let mire = MireAppend::event_store(events.clone());
    let stream = Stream::new();
    let batch = Batch::new(3);

    let outcome = append(&mire, &stream, 0, &batch.events()).await;
    assert_eq!(outcome, AppendOutcome::Recorded { appended: 3 });
    let recorded = events
        .read_stream(&stream.name, StreamQuery::default())
        .await
        .unwrap();
    assert_eq!(recorded_ids(&events, &stream).await, batch.ids);
    assert_eq!(recorded[1].data, batch.payloads[1]);
    assert_eq!(recorded[1].event_type, "Noted");
    assert_eq!(mire.version(stream.address()).await.unwrap(), 3);
}

#[tokio::test]
async fn a_replayed_batch_records_nothing_twice() {
    let events = store().await;
    let mire = MireAppend::event_store(events.clone());
    let stream = Stream::new();
    append(&mire, &stream, 0, &Batch::new(1).events()).await;
    let batch = Batch::new(2);
    append(&mire, &stream, 1, &batch.events()).await;

    let replay = append(&mire, &stream, 1, &batch.events()).await;
    assert_eq!(replay, AppendOutcome::Recorded { appended: 0 });
    assert_eq!(recorded_ids(&events, &stream).await[1..], batch.ids);
}

#[tokio::test]
async fn a_replay_finds_its_write_by_position_behind_a_long_unrelated_history() {
    let events = store().await;
    let mire = MireAppend::event_store(events.clone());
    let stream = Stream::new();
    let ours = Batch::new(2);
    append(&mire, &stream, 0, &ours.events()).await;
    let history = Batch::new(500);
    append(&mire, &stream, 2, &history.events()).await;

    let replay = append(&mire, &stream, 0, &ours.events()).await;
    assert_eq!(replay, AppendOutcome::Recorded { appended: 0 });
    assert_eq!(mire.version(stream.address()).await.unwrap(), 502);
}

#[tokio::test]
async fn a_batch_that_grew_after_a_lost_ack_appends_only_its_new_tail() {
    let events = store().await;
    let mire = MireAppend::event_store(events.clone());
    let stream = Stream::new();
    let batch = Batch::new(3);
    let all = batch.events();
    append(&mire, &stream, 0, &all[..1]).await;

    let outcome = append(&mire, &stream, 0, &all).await;
    assert_eq!(outcome, AppendOutcome::Recorded { appended: 2 });
    assert_eq!(recorded_ids(&events, &stream).await, batch.ids);
}

#[tokio::test]
async fn a_batch_behind_someone_elses_write_is_a_conflict() {
    let events = store().await;
    let mire = MireAppend::event_store(events.clone());
    let stream = Stream::new();
    let (theirs, ours) = (Batch::new(1), Batch::new(1));
    append(&mire, &stream, 0, &theirs.events()).await;

    for at in [0, 4] {
        let outcome = append(&mire, &stream, at, &ours.events()).await;
        assert_eq!(outcome, AppendOutcome::Conflict { recorded: 0 });
    }
    assert_eq!(recorded_ids(&events, &stream).await, theirs.ids);
}

#[tokio::test]
async fn a_conflict_after_a_partly_recorded_batch_says_how_much_is_on_the_stream() {
    let events = store().await;
    let mire = MireAppend::event_store(events.clone());
    let stream = Stream::new();
    let (ours, theirs) = (Batch::new(3), Batch::new(1));
    let all = ours.events();
    append(&mire, &stream, 0, &all[..1]).await;
    append(&mire, &stream, 1, &theirs.events()).await;

    let outcome = append(&mire, &stream, 0, &all).await;
    assert_eq!(outcome, AppendOutcome::Conflict { recorded: 1 });
    assert_eq!(
        recorded_ids(&events, &stream).await,
        [ours.ids[0], theirs.ids[0]]
    );
}

#[tokio::test]
async fn the_partition_addresses_the_stream_without_naming_it() {
    let events = store().await;
    let mire = MireAppend::event_store(events.clone());
    let stream = Stream::new();
    assert!(!stream.name.contains(&stream.partition));
    assert_eq!(mire.version(stream.address()).await.unwrap(), 0);
    let batch = Batch::new(1);
    append(&mire, &stream, 0, &batch.events()).await;
    assert_eq!(recorded_ids(&events, &stream).await, batch.ids);
}
