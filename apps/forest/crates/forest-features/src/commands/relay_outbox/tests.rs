use std::{sync::Mutex, time::Duration};

use async_trait::async_trait;
use forest_infrastructure::ports::mire_append::{EVENT_ID, MireAppendError, MireAppendPort};
use forest_persistence::outbox::{
    Staged,
    testing::{insert_unchecked, stage_committed},
};
use mire::EventStore;
use serde_json::json;
use sqlx::PgPool;
use tokio::sync::Notify;
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

use super::*;

const CATEGORY: &str = "forest-outbox-test";

struct World {
    pool: PgPool,
    events: EventStore,
    partition: String,
}

impl World {
    async fn new() -> Self {
        let url = std::env::var("DATABASE_URL").expect("DATABASE_URL points at the dev database");
        let pool = PgPool::connect(&url).await.unwrap();
        let events = EventStore::new(pool.clone());
        events.migrate().await.unwrap();
        Self {
            pool,
            events,
            partition: format!("project/{}", Uuid::now_v7()),
        }
    }

    fn stream(&self, name: &str) -> String {
        format!("relay-test/{}/{name}", Uuid::now_v7())
    }

    fn address<'a>(&'a self, stream: &'a str) -> StreamAddress<'a> {
        StreamAddress {
            partition: &self.partition,
            stream,
            category: CATEGORY,
        }
    }

    fn outbox(&self) -> PgOutbox {
        PgOutbox::new(self.pool.clone())
    }

    fn mire(&self) -> MireAppend {
        MireAppend::event_store(self.events.clone())
    }

    fn relay(&self) -> OutboxRelay {
        self.relay_through(self.mire())
    }

    fn relay_through(&self, mire: MireAppend) -> OutboxRelay {
        OutboxRelay::new(self.outbox(), mire, EventTypes::new(["Noted"]))
            .for_partition(self.partition.clone())
    }

    async fn stage(&self, stream: &str, event_type: &str, expected_version: Option<i64>) -> Uuid {
        let id = Uuid::now_v7();
        let payload = json!({ "id": id });
        stage_committed(
            &self.pool,
            &Staged {
                id,
                tenant_id: Uuid::nil(),
                partition_key: &self.partition,
                stream,
                category: CATEGORY,
                expected_version,
                event_type,
                payload: &payload,
            },
        )
        .await
        .unwrap();
        id
    }

    async fn foreign_write(&self, stream: &str) {
        let payload = json!({});
        let theirs = AppendEvent {
            id: Uuid::now_v7(),
            event_type: "Noted",
            payload: &payload,
        };
        let mire = self.mire();
        let at = mire.version(self.address(stream)).await.unwrap();
        let outcome = mire
            .append(self.address(stream), at, &[theirs])
            .await
            .unwrap();
        assert!(matches!(outcome, AppendOutcome::Recorded { .. }));
    }

    async fn stale_claim(&self) -> Batch {
        self.outbox()
            .claim(Some(&self.partition), 100, 0.0)
            .await
            .unwrap()
            .unwrap()
    }

    async fn recorded(&self, stream: &str) -> Vec<Uuid> {
        self.events
            .read_stream_all(stream, 0)
            .await
            .unwrap_or_default()
            .iter()
            .map(|event| event.metadata[EVENT_ID].as_str().unwrap().parse().unwrap())
            .collect()
    }

    async fn nothing_due(&self) -> bool {
        self.outbox()
            .claim(Some(&self.partition), 100, 30.0)
            .await
            .unwrap()
            .is_none()
    }

    async fn parked(&self, stream: &str) -> Option<(Uuid, String)> {
        self.outbox()
            .parked(1000)
            .await
            .unwrap()
            .into_iter()
            .find(|parked| parked.stream == stream)
            .map(|parked| (parked.id, parked.reason))
    }
}

/// Records the append in mire, then reports a failure, as a relay whose connection dropped before
/// mire's acknowledgement arrived would see it.
struct LosesAck(MireAppend);

#[async_trait]
impl MireAppendPort for LosesAck {
    async fn append(
        &self,
        address: StreamAddress<'_>,
        at: i64,
        events: &[AppendEvent<'_>],
    ) -> Result<AppendOutcome, MireAppendError> {
        self.0.append(address, at, events).await?;
        Err(MireAppendError("acknowledgement lost".into()))
    }

    async fn version(&self, address: StreamAddress<'_>) -> Result<i64, MireAppendError> {
        self.0.version(address).await
    }
}

/// Holds an append until `go` is notified, after announcing it on `waiting`, then runs it and
/// announces `done`. Two of these order two relays' appends exactly.
struct Gate {
    inner: MireAppend,
    waiting: Arc<Notify>,
    go: Arc<Notify>,
    done: Arc<Notify>,
}

#[async_trait]
impl MireAppendPort for Gate {
    async fn append(
        &self,
        address: StreamAddress<'_>,
        at: i64,
        events: &[AppendEvent<'_>],
    ) -> Result<AppendOutcome, MireAppendError> {
        self.waiting.notify_one();
        self.go.notified().await;
        let outcome = self.inner.append(address, at, events).await;
        self.done.notify_one();
        outcome
    }

    async fn version(&self, address: StreamAddress<'_>) -> Result<i64, MireAppendError> {
        self.inner.version(address).await
    }
}

#[derive(Default)]
struct Addresses(Mutex<Vec<(String, String)>>);

struct Recording(MireAppend, Arc<Addresses>);

#[async_trait]
impl MireAppendPort for Recording {
    async fn append(
        &self,
        address: StreamAddress<'_>,
        at: i64,
        events: &[AppendEvent<'_>],
    ) -> Result<AppendOutcome, MireAppendError> {
        self.1
            .0
            .lock()
            .unwrap()
            .push((address.partition.to_owned(), address.stream.to_owned()));
        self.0.append(address, at, events).await
    }

    async fn version(&self, address: StreamAddress<'_>) -> Result<i64, MireAppendError> {
        self.1
            .0
            .lock()
            .unwrap()
            .push((address.partition.to_owned(), address.stream.to_owned()));
        self.0.version(address).await
    }
}

#[tokio::test]
async fn staged_facts_reach_their_streams_in_staged_order_and_leave_the_outbox() {
    let world = World::new().await;
    let (a, b) = (world.stream("a"), world.stream("b"));
    let a1 = world.stage(&a, "Noted", Some(0)).await;
    let b1 = world.stage(&b, "Noted", None).await;
    let a2 = world.stage(&a, "Noted", Some(1)).await;
    let a3 = world.stage(&a, "Noted", None).await;

    assert_eq!(world.relay().drain().await.unwrap(), 4);
    assert_eq!(world.recorded(&a).await, vec![a1, a2, a3]);
    assert_eq!(world.recorded(&b).await, vec![b1]);
    assert!(world.nothing_due().await);
}

#[tokio::test]
async fn the_relay_addresses_mire_with_the_staged_partition() {
    let world = World::new().await;
    let stream = world.stream("a");
    assert!(!stream.contains(&world.partition));
    world.stage(&stream, "Noted", None).await;
    let seen = Arc::new(Addresses::default());

    world
        .relay_through(MireAppend::new(Recording(world.mire(), Arc::clone(&seen))))
        .drain()
        .await
        .unwrap();
    let seen = seen.0.lock().unwrap();
    assert!(!seen.is_empty());
    assert!(
        seen.iter()
            .all(|(partition, at)| partition == &world.partition && at == &stream)
    );
}

#[tokio::test]
async fn concurrent_relays_append_each_fact_once_in_order() {
    let world = World::new().await;
    let streams: Vec<String> = (0..4).map(|n| world.stream(&n.to_string())).collect();
    let mut staged = vec![Vec::new(); streams.len()];
    for round in 0..5 {
        for (n, (stream, ids)) in streams.iter().zip(&mut staged).enumerate() {
            let expected_version = (n % 2 == 0).then_some(round);
            ids.push(world.stage(stream, "Noted", expected_version).await);
        }
    }

    let relays: Vec<_> = (0..4).map(|_| world.relay()).collect();
    let appended: usize = futures::future::join_all(relays.iter().map(|relay| relay.drain()))
        .await
        .into_iter()
        .map(Result::unwrap)
        .sum();
    assert_eq!(appended, 20);
    for (stream, ids) in streams.iter().zip(&staged) {
        assert_eq!(&world.recorded(stream).await, ids);
    }
    assert!(world.nothing_due().await);
}

#[tokio::test]
async fn a_relay_that_lost_mires_ack_records_nothing_twice() {
    let world = World::new().await;
    let (exact, any) = (world.stream("exact"), world.stream("any"));
    world.foreign_write(&any).await;
    let ids = [
        world.stage(&exact, "Noted", Some(0)).await,
        world.stage(&any, "Noted", None).await,
    ];

    let unlucky = world.relay_through(MireAppend::new(LosesAck(world.mire())));
    assert_eq!(unlucky.drain().await.unwrap(), 0);
    assert_eq!(world.recorded(&exact).await, vec![ids[0]]);
    assert_eq!(world.recorded(&any).await[1..], [ids[1]]);
    let later = world.stage(&any, "Noted", None).await;
    world.foreign_write(&any).await;

    tokio::time::sleep(Duration::from_millis(2100)).await;
    world.relay().drain().await.unwrap();
    assert_eq!(world.recorded(&exact).await, vec![ids[0]]);
    let on_any = world.recorded(&any).await;
    assert_eq!(on_any.len(), 4, "the lost append is not repeated");
    assert_eq!(on_any[1], ids[1]);
    assert_eq!(on_any[3], later);
    assert!(world.nothing_due().await);
}

/// A relay stalls with its lease at version V; its lease expires and a second relay takes the
/// rows over at V. The first commits its append between the second's claim and the second's
/// compare-and-set. The second must find that write, neither parking an exact fact nor moving an
/// any-version fact past it to append it again.
#[tokio::test]
async fn a_takeover_that_loses_the_race_to_the_stalled_relay_settles_its_write() {
    for expected_version in [Some(1), None] {
        let world = World::new().await;
        let stream = world.stream("raced");
        world.foreign_write(&stream).await;
        let id = world.stage(&stream, "Noted", expected_version).await;

        let mut stalled = world.stale_claim().await;
        if expected_version.is_none() {
            assert!(world.outbox().observe(stalled.lease, 1).await.unwrap());
            stalled.rows[0].observed_version = Some(1);
        }
        let (first_waiting, first_go, first_done) =
            (Arc::default(), Arc::new(Notify::new()), Arc::default());
        let first = world.relay_through(MireAppend::new(Gate {
            inner: world.mire(),
            waiting: Arc::clone(&first_waiting),
            go: Arc::clone(&first_go),
            done: Arc::clone(&first_done),
        }));
        let (second_waiting, second_go) = (Arc::new(Notify::new()), Arc::new(Notify::new()));
        let second = world.relay_through(MireAppend::new(Gate {
            inner: world.mire(),
            waiting: Arc::clone(&second_waiting),
            go: Arc::clone(&second_go),
            done: Arc::default(),
        }));

        let first_run = tokio::spawn(async move { first.relay(&stalled).await.unwrap() });
        first_waiting.notified().await;
        let second_run = tokio::spawn(async move { second.drain().await.unwrap() });
        second_waiting.notified().await;
        first_go.notify_one();
        first_done.notified().await;
        second_go.notify_one();

        assert_eq!(first_run.await.unwrap(), Relayed::Appended(1));
        second_run.await.unwrap();
        assert_eq!(
            world.recorded(&stream).await[1..],
            [id],
            "{expected_version:?}"
        );
        assert_eq!(world.parked(&stream).await, None, "{expected_version:?}");
        assert!(world.nothing_due().await, "{expected_version:?}");
    }
}

#[tokio::test]
async fn a_relay_whose_lease_expired_before_it_appended_neither_duplicates_nor_parks() {
    let world = World::new().await;
    let (exact, any, observed) = (
        world.stream("exact"),
        world.stream("any"),
        world.stream("observed"),
    );
    let mut expired = Vec::new();
    for (stream, expected_version) in [(&exact, Some(0)), (&any, None), (&observed, None)] {
        let id = world.stage(stream, "Noted", expected_version).await;
        let mut stale = world.stale_claim().await;
        if stream == &observed {
            assert!(world.outbox().observe(stale.lease, 0).await.unwrap());
            stale.rows[0].observed_version = Some(0);
        }
        expired.push((stream, id, stale));
    }

    world.relay().drain().await.unwrap();
    for (stream, id, stale) in &expired {
        let outcome = world.relay().relay(stale).await.unwrap();
        assert!(
            matches!(outcome, Relayed::Appended(_) | Relayed::LeaseLost),
            "{stream}: {outcome:?}"
        );
        assert_eq!(world.recorded(stream).await, vec![*id], "{stream}");
        assert_eq!(world.parked(stream).await, None, "{stream}");
    }
    assert!(world.nothing_due().await);
}

#[tokio::test]
async fn another_writer_on_an_any_version_stream_is_waited_out_not_parked() {
    let world = World::new().await;
    let stream = world.stream("busy");
    let ours = world.stage(&stream, "Noted", None).await;
    let first = world.stale_claim().await;
    assert!(world.outbox().observe(first.lease, 0).await.unwrap());
    world.foreign_write(&stream).await;

    world.relay().drain().await.unwrap();
    let recorded = world.recorded(&stream).await;
    assert_eq!(recorded.len(), 2);
    assert_eq!(recorded[1], ours);
    assert_eq!(world.parked(&stream).await, None);
}

#[tokio::test]
async fn a_conflict_parks_its_stream_and_other_streams_keep_flowing() {
    let world = World::new().await;
    let (taken, free) = (world.stream("taken"), world.stream("free"));
    world.foreign_write(&taken).await;
    let ours = world.stage(&taken, "Noted", Some(0)).await;
    world.stage(&taken, "Noted", None).await;
    let other = world.stage(&free, "Noted", None).await;

    world.relay().drain().await.unwrap();
    assert_eq!(world.recorded(&free).await, vec![other]);
    assert_eq!(
        world.recorded(&taken).await.len(),
        1,
        "nothing of ours reached it"
    );
    let parked = (ours, "expected version conflict".to_owned());
    assert_eq!(world.parked(&taken).await, Some(parked.clone()));
    assert!(
        world.nothing_due().await,
        "nothing behind the parked fact moves"
    );

    world.outbox().release(&taken).await.unwrap();
    world.relay().drain().await.unwrap();
    assert_eq!(
        world.parked(&taken).await,
        Some(parked),
        "a released conflict parks again rather than skipping"
    );
    assert_eq!(world.recorded(&taken).await.len(), 1);
}

#[tokio::test]
async fn an_unregistered_event_type_parks_rather_than_guessing() {
    let world = World::new().await;
    let stream = world.stream("a");
    let unknown = world.stage(&stream, "Unregistered", None).await;
    world.stage(&stream, "Noted", None).await;

    world.relay().drain().await.unwrap();
    assert!(world.recorded(&stream).await.is_empty());
    assert_eq!(
        world.parked(&stream).await,
        Some((unknown, "unknown event type".to_owned()))
    );
}

#[tokio::test]
async fn a_relay_that_dies_mid_batch_leaves_the_rows_for_the_next_one() {
    let world = World::new().await;
    let stream = world.stream("a");
    let ids = [
        world.stage(&stream, "Noted", None).await,
        world.stage(&stream, "Noted", None).await,
    ];
    world.stale_claim().await;

    world.relay().drain().await.unwrap();
    assert_eq!(world.recorded(&stream).await, ids);
    assert!(world.nothing_due().await);
}

async fn until_recorded(world: &World, stream: &str, ids: &[Uuid], what: &str) {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    while world.recorded(stream).await != ids {
        assert!(tokio::time::Instant::now() < deadline, "{what}");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

#[tokio::test]
async fn following_relays_a_committed_stage_without_waiting_for_a_sweep() {
    let world = World::new().await;
    let relay = world.relay();
    let cancel = CancellationToken::new();
    let following = tokio::spawn({
        let cancel = cancel.clone();
        async move { relay.follow(cancel).await }
    });
    tokio::time::sleep(Duration::from_millis(300)).await;
    let stream = world.stream("woken");
    let woken = world.stage(&stream, "Noted", None).await;
    until_recorded(
        &world,
        &stream,
        &[woken],
        "a notification did not wake the relay",
    )
    .await;
    cancel.cancel();
    following.await.unwrap();
}

#[tokio::test]
async fn the_sweep_relays_rows_no_notification_announced() {
    let world = World::new().await;
    let stream = world.stream("swept");
    let swept = world.stage(&stream, "Noted", None).await;
    let relay = world.relay();
    let cancel = CancellationToken::new();
    let sweeping = tokio::spawn({
        let cancel = cancel.clone();
        async move { relay.sweep(Duration::from_millis(100), cancel).await }
    });
    until_recorded(
        &world,
        &stream,
        &[swept],
        "the sweep did not relay a quiet row",
    )
    .await;
    cancel.cancel();
    sweeping.await.unwrap();
}

#[tokio::test]
async fn a_fact_under_another_address_on_the_same_stream_is_parked_not_rerouted() {
    let world = World::new().await;
    let stream = world.stream("bound");
    let first = world.stage(&stream, "Noted", None).await;
    let payload = json!({});
    let elsewhere = format!("{}-other", world.partition);
    let stray = Uuid::now_v7();
    insert_unchecked(
        &world.pool,
        &Staged {
            id: stray,
            tenant_id: Uuid::nil(),
            partition_key: &elsewhere,
            stream: &stream,
            category: CATEGORY,
            expected_version: None,
            event_type: "Noted",
            payload: &payload,
        },
    )
    .await
    .unwrap();
    let seen = Arc::new(Addresses::default());

    world
        .relay_through(MireAppend::new(Recording(world.mire(), Arc::clone(&seen))))
        .drain()
        .await
        .unwrap();
    assert_eq!(world.recorded(&stream).await, vec![first]);
    assert!(
        seen.0
            .lock()
            .unwrap()
            .iter()
            .all(|(partition, _)| partition == &world.partition),
        "nothing was sent under the stray address"
    );
    assert_eq!(
        world.parked(&stream).await,
        Some((stray, "stream address changed".to_owned()))
    );
}

/// A stalled relay recorded exact-version A; another writer then advanced the stream, and the
/// takeover claims A together with any-version B staged since. B asked for no version, so it
/// follows the other writer rather than parking behind A's settled conflict.
#[tokio::test]
async fn an_any_version_fact_behind_a_settled_exact_one_follows_another_writer() {
    let world = World::new().await;
    let stream = world.stream("mixed");
    let a = world.stage(&stream, "Noted", Some(0)).await;
    let stalled = world.stale_claim().await;
    let payload = &stalled.rows[0].payload;
    let recorded = world
        .mire()
        .append(
            world.address(&stream),
            0,
            &[AppendEvent {
                id: a,
                event_type: "Noted",
                payload,
            }],
        )
        .await
        .unwrap();
    assert_eq!(recorded, AppendOutcome::Recorded { appended: 1 });
    world.foreign_write(&stream).await;
    let b = world.stage(&stream, "Noted", None).await;

    world.relay().drain().await.unwrap();
    let on_stream = world.recorded(&stream).await;
    assert_eq!(on_stream.len(), 3);
    assert_eq!((on_stream[0], on_stream[2]), (a, b));
    assert_eq!(world.parked(&stream).await, None);
    assert!(world.nothing_due().await);
}
