use std::time::Duration;

use serde_json::json;
use sqlx::{PgPool, Postgres, Transaction};
use uuid::Uuid;

use super::*;

// The backlog and the notification channel are shared by every test in this binary.
static SERIAL: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

async fn pool() -> PgPool {
    let url = std::env::var("DATABASE_URL").expect("DATABASE_URL points at the dev database");
    PgPool::connect(&url).await.unwrap()
}

struct Partition(String);

impl Partition {
    fn new() -> Self {
        Self(format!("test-{}", Uuid::now_v7()))
    }

    fn stream(&self, name: &str) -> String {
        format!("{}/{name}", self.0)
    }

    async fn stage(&self, pool: &PgPool, stream: &str, expected_version: Option<i64>) -> Uuid {
        let id = Uuid::now_v7();
        let payload = json!({ "n": id.to_string() });
        let mut tx = pool.begin().await.unwrap();
        stage(
            &mut tx,
            &Staged {
                id,
                tenant_id: Uuid::nil(),
                partition_key: &self.0,
                stream,
                category: "forest-outbox-test",
                expected_version,
                event_type: "Noted",
                payload: &payload,
            },
        )
        .await
        .unwrap();
        tx.commit().await.unwrap();
        id
    }

    async fn claim(&self, outbox: &PgOutbox) -> Option<Batch> {
        outbox.claim(Some(&self.0), 100, 30.0).await.unwrap()
    }
}

fn ids(batch: &Batch) -> Vec<Uuid> {
    batch.rows.iter().map(|row| row.id).collect()
}

#[tokio::test]
async fn staging_the_same_fact_twice_keeps_one_row_and_wakes_listeners_once_committed() {
    let _serial = SERIAL.lock().await;
    let pool = pool().await;
    let outbox = PgOutbox::new(pool.clone());
    let mut listener = outbox.listen().await.unwrap();
    let partition = Partition::new();
    let stream = partition.stream("a");

    let id = Uuid::now_v7();
    let payload = json!({ "k": "v" });
    let event = Staged {
        id,
        tenant_id: Uuid::nil(),
        partition_key: &partition.0,
        stream: &stream,
        category: "forest-outbox-test",
        expected_version: None,
        event_type: "Noted",
        payload: &payload,
    };
    let mut tx = pool.begin().await.unwrap();
    stage(&mut tx, &event).await.unwrap();
    stage(&mut tx, &event).await.unwrap();
    assert!(
        tokio::time::timeout(Duration::from_millis(200), listener.recv())
            .await
            .is_err(),
        "an uncommitted stage must not wake the relay"
    );
    tx.commit().await.unwrap();
    let woken = tokio::time::timeout(Duration::from_secs(5), listener.recv())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(woken.channel(), CHANNEL);
    assert_eq!(woken.payload(), "");
    assert!(
        tokio::time::timeout(Duration::from_millis(200), listener.recv())
            .await
            .is_err(),
        "a repeated stage does not wake again"
    );

    let batch = partition.claim(&outbox).await.unwrap();
    assert_eq!(ids(&batch), vec![id]);
    assert_eq!(batch.rows[0].payload, payload);
    assert_eq!(batch.rows[0].attempts, 1);
    assert_eq!(outbox.acknowledge(batch.lease, &[id]).await.unwrap(), 1);
}

#[tokio::test]
async fn a_rolled_back_stage_leaves_nothing_to_relay() {
    let _serial = SERIAL.lock().await;
    let pool = pool().await;
    let outbox = PgOutbox::new(pool.clone());
    let partition = Partition::new();
    let mut tx = pool.begin().await.unwrap();
    let payload = json!({});
    stage(
        &mut tx,
        &Staged {
            id: Uuid::now_v7(),
            tenant_id: Uuid::nil(),
            partition_key: &partition.0,
            stream: &partition.stream("a"),
            category: "forest-outbox-test",
            expected_version: None,
            event_type: "Noted",
            payload: &payload,
        },
    )
    .await
    .unwrap();
    tx.rollback().await.unwrap();
    assert!(partition.claim(&outbox).await.is_none());
}

#[tokio::test]
async fn a_claim_takes_one_stream_in_staged_order_and_concurrent_claims_never_share_it() {
    let _serial = SERIAL.lock().await;
    let pool = pool().await;
    let outbox = PgOutbox::new(pool.clone());
    let partition = Partition::new();
    let (a, b) = (partition.stream("a"), partition.stream("b"));
    let a1 = partition.stage(&pool, &a, Some(0)).await;
    let b1 = partition.stage(&pool, &b, None).await;
    let a2 = partition.stage(&pool, &a, Some(1)).await;
    let a3 = partition.stage(&pool, &a, None).await;

    let (first, second) = tokio::join!(partition.claim(&outbox), partition.claim(&outbox));
    let (first, second) = (first.unwrap(), second.unwrap());
    let (on_a, on_b) = if first.rows[0].stream == a {
        (first, second)
    } else {
        (second, first)
    };
    assert_eq!(ids(&on_a), vec![a1, a2, a3]);
    assert_eq!(ids(&on_b), vec![b1]);
    assert!(
        partition.claim(&outbox).await.is_none(),
        "leased streams are not claimable"
    );

    outbox.acknowledge(on_a.lease, &ids(&on_a)).await.unwrap();
    outbox.acknowledge(on_b.lease, &ids(&on_b)).await.unwrap();
}

#[tokio::test]
async fn an_outcome_needs_the_lease_that_claimed_the_rows() {
    let _serial = SERIAL.lock().await;
    let pool = pool().await;
    let outbox = PgOutbox::new(pool.clone());
    let partition = Partition::new();
    let id = partition.stage(&pool, &partition.stream("a"), None).await;
    let batch = partition.claim(&outbox).await.unwrap();

    assert_eq!(outbox.acknowledge(Uuid::now_v7(), &[id]).await.unwrap(), 0);
    outbox.retry_later(Uuid::now_v7(), "stale").await.unwrap();
    outbox.park(Uuid::now_v7(), id, "stale").await.unwrap();
    assert!(
        outbox
            .parked(1000)
            .await
            .unwrap()
            .iter()
            .all(|p| p.id != id)
    );

    assert_eq!(outbox.acknowledge(batch.lease, &[id]).await.unwrap(), 1);
}

#[tokio::test]
async fn a_lease_that_expires_lets_another_relay_retry_the_same_rows() {
    let _serial = SERIAL.lock().await;
    let pool = pool().await;
    let outbox = PgOutbox::new(pool.clone());
    let partition = Partition::new();
    let id = partition.stage(&pool, &partition.stream("a"), None).await;

    let lost = outbox
        .claim(Some(&partition.0), 100, 0.0)
        .await
        .unwrap()
        .unwrap();
    let retried = partition.claim(&outbox).await.unwrap();
    assert_eq!(ids(&retried), vec![id]);
    assert_eq!(retried.rows[0].attempts, 2);
    assert_eq!(outbox.acknowledge(lost.lease, &[id]).await.unwrap(), 0);
    assert_eq!(outbox.acknowledge(retried.lease, &[id]).await.unwrap(), 1);
}

#[tokio::test]
async fn a_retry_backs_off_the_whole_stream() {
    let _serial = SERIAL.lock().await;
    let pool = pool().await;
    let outbox = PgOutbox::new(pool.clone());
    let partition = Partition::new();
    let stream = partition.stream("a");
    partition.stage(&pool, &stream, None).await;
    partition.stage(&pool, &stream, None).await;

    let batch = partition.claim(&outbox).await.unwrap();
    outbox
        .retry_later(batch.lease, "mire unavailable")
        .await
        .unwrap();
    assert!(
        partition.claim(&outbox).await.is_none(),
        "a backed-off head holds its stream"
    );
    sqlx::query!(
        "UPDATE forest_outbox SET next_attempt_at = clock_timestamp() WHERE partition_key = $1",
        partition.0
    )
    .execute(&pool)
    .await
    .unwrap();
    let again = partition.claim(&outbox).await.unwrap();
    assert_eq!(again.rows.len(), 2);
    assert_eq!(again.rows[0].attempts, 2);
    outbox.acknowledge(again.lease, &ids(&again)).await.unwrap();
}

#[tokio::test]
async fn a_parked_row_blocks_only_its_own_stream_until_released() {
    let _serial = SERIAL.lock().await;
    let pool = pool().await;
    let outbox = PgOutbox::new(pool.clone());
    let partition = Partition::new();
    let (a, b) = (partition.stream("a"), partition.stream("b"));
    let a1 = partition.stage(&pool, &a, Some(4)).await;
    let a2 = partition.stage(&pool, &a, None).await;

    let batch = partition.claim(&outbox).await.unwrap();
    outbox
        .park(batch.lease, a1, "expected version conflict")
        .await
        .unwrap();
    let b1 = partition.stage(&pool, &b, None).await;
    let a3 = partition.stage(&pool, &a, None).await;

    let next = partition.claim(&outbox).await.unwrap();
    assert_eq!(ids(&next), vec![b1], "other streams keep flowing");
    outbox.acknowledge(next.lease, &[b1]).await.unwrap();
    assert!(
        partition.claim(&outbox).await.is_none(),
        "nothing behind a parked row moves"
    );
    let parked = outbox.parked(1000).await.unwrap();
    let parked = parked.iter().find(|p| p.id == a1).unwrap();
    assert_eq!(parked.stream, a);
    assert_eq!(parked.reason, "expected version conflict");

    assert_eq!(outbox.release(&a).await.unwrap(), 1);
    let resumed = partition.claim(&outbox).await.unwrap();
    assert_eq!(ids(&resumed), vec![a1, a2, a3]);
    assert_eq!(resumed.rows[0].attempts, 1);
    outbox
        .acknowledge(resumed.lease, &ids(&resumed))
        .await
        .unwrap();
}

#[tokio::test]
async fn the_backlog_reports_age_and_parked_streams() {
    let _serial = SERIAL.lock().await;
    let pool = pool().await;
    let outbox = PgOutbox::new(pool.clone());
    let partition = Partition::new();
    let before = outbox.backlog().await.unwrap();
    let id = partition.stage(&pool, &partition.stream("a"), None).await;
    let staged = outbox.backlog().await.unwrap();
    assert_eq!(staged.pending, before.pending + 1);
    assert!(staged.oldest_pending_seconds.is_some_and(|age| age >= 0.0));

    let batch = partition.claim(&outbox).await.unwrap();
    outbox
        .park(batch.lease, id, "unknown event type")
        .await
        .unwrap();
    assert_eq!(
        outbox.backlog().await.unwrap().parked_streams,
        before.parked_streams + 1
    );
    outbox.release(&partition.stream("a")).await.unwrap();
    let batch = partition.claim(&outbox).await.unwrap();
    outbox.acknowledge(batch.lease, &[id]).await.unwrap();
}

async fn stage_in(conn: &mut Transaction<'_, Postgres>, partition: &str, stream: &str, id: Uuid) {
    stage(
        conn,
        &Staged {
            id,
            tenant_id: Uuid::nil(),
            partition_key: partition,
            stream,
            category: "forest-outbox-test",
            expected_version: None,
            event_type: "Noted",
            payload: &json!({}),
        },
    )
    .await
    .unwrap();
}

#[tokio::test]
async fn producers_staging_one_stream_commit_in_the_order_they_staged() {
    let _serial = SERIAL.lock().await;
    let pool = pool().await;
    let outbox = PgOutbox::new(pool.clone());
    let partition = Partition::new();
    let (shared, other) = (partition.stream("shared"), partition.stream("other"));
    let (first, second, elsewhere) = (Uuid::now_v7(), Uuid::now_v7(), Uuid::now_v7());

    let mut held = pool.begin().await.unwrap();
    stage_in(&mut held, &partition.0, &shared, first).await;
    let waiting = tokio::spawn({
        let (pool, partition, shared) = (pool.clone(), partition.0.clone(), shared.clone());
        async move {
            let mut tx = pool.begin().await.unwrap();
            stage_in(&mut tx, &partition, &shared, second).await;
            tx.commit().await.unwrap();
        }
    });
    let mut unrelated = pool.begin().await.unwrap();
    tokio::time::timeout(
        Duration::from_secs(5),
        stage_in(&mut unrelated, &partition.0, &other, elsewhere),
    )
    .await
    .expect("another stream does not wait");
    unrelated.commit().await.unwrap();
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!(
        !waiting.is_finished(),
        "a second producer on the stream waits for the first to commit"
    );

    let early = partition.claim(&outbox).await.unwrap();
    assert_eq!(ids(&early), vec![elsewhere]);
    outbox.acknowledge(early.lease, &[elsewhere]).await.unwrap();
    assert!(
        partition.claim(&outbox).await.is_none(),
        "nothing of the shared stream is committed"
    );

    held.commit().await.unwrap();
    waiting.await.unwrap();
    let batch = partition.claim(&outbox).await.unwrap();
    assert_eq!(ids(&batch), vec![first, second]);
    outbox.acknowledge(batch.lease, &ids(&batch)).await.unwrap();
}

#[tokio::test]
async fn an_observed_version_stays_with_the_rows_across_claims() {
    let _serial = SERIAL.lock().await;
    let pool = pool().await;
    let outbox = PgOutbox::new(pool.clone());
    let partition = Partition::new();
    let id = partition.stage(&pool, &partition.stream("a"), None).await;

    let first = outbox
        .claim(Some(&partition.0), 100, 0.0)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(first.rows[0].observed_version, None);
    assert!(outbox.observe(first.lease, 7).await.unwrap());
    let retry = partition.claim(&outbox).await.unwrap();
    assert_eq!(retry.rows[0].observed_version, Some(7));
    assert!(!outbox.observe(Uuid::now_v7(), 9).await.unwrap());
    outbox.unlease(retry.lease).await.unwrap();
    let again = partition.claim(&outbox).await.unwrap();
    assert_eq!(
        again.rows[0].observed_version,
        Some(7),
        "only the lease holder observes"
    );
    outbox.acknowledge(again.lease, &[id]).await.unwrap();
}

#[tokio::test]
async fn the_lagging_streams_lead_with_the_oldest_backlog() {
    let _serial = SERIAL.lock().await;
    let pool = pool().await;
    let outbox = PgOutbox::new(pool.clone());
    let partition = Partition::new();
    let (old, new) = (partition.stream("old"), partition.stream("new"));
    partition.stage(&pool, &old, None).await;
    partition.stage(&pool, &old, None).await;
    partition.stage(&pool, &new, None).await;

    let lagging = outbox.lagging(10_000).await.unwrap();
    let at = |stream: &str| lagging.iter().position(|lag| lag.stream == stream).unwrap();
    assert!(at(&old) < at(&new));
    assert_eq!(lagging[at(&old)].pending, 2);
    assert!(!lagging[at(&old)].parked);

    for _ in 0..2 {
        let batch = partition.claim(&outbox).await.unwrap();
        outbox.acknowledge(batch.lease, &ids(&batch)).await.unwrap();
    }
}

#[tokio::test]
async fn a_stream_with_pending_facts_refuses_a_fact_for_another_address() {
    let _serial = SERIAL.lock().await;
    let pool = pool().await;
    let outbox = PgOutbox::new(pool.clone());
    let partition = Partition::new();
    let stream = partition.stream("bound");
    let first = partition.stage(&pool, &stream, None).await;
    let payload = json!({});
    let elsewhere = format!("{}-other", partition.0);
    for (partition_key, category) in [
        (elsewhere.as_str(), "forest-outbox-test"),
        (partition.0.as_str(), "forest-outbox-other"),
    ] {
        let mut tx = pool.begin().await.unwrap();
        let refused = stage(
            &mut tx,
            &Staged {
                id: Uuid::now_v7(),
                tenant_id: Uuid::nil(),
                partition_key,
                stream: &stream,
                category,
                expected_version: None,
                event_type: "Noted",
                payload: &payload,
            },
        )
        .await;
        assert!(
            matches!(refused, Err(StageError::AddressConflict)),
            "{partition_key} {category}"
        );
        tx.rollback().await.unwrap();
    }

    let batch = partition.claim(&outbox).await.unwrap();
    assert_eq!(ids(&batch), vec![first]);
    outbox.acknowledge(batch.lease, &[first]).await.unwrap();
}
