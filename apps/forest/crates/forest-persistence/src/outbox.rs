use sqlx::{PgPool, Postgres, Transaction, postgres::PgListener};
use uuid::Uuid;

/// The channel a staged row notifies on commit, without a payload. A notification is only a
/// wake-up: the relay's sweep finds the same rows without it.
pub const CHANNEL: &str = "forest_outbox";

/// A fact to append to a mire stream once the caller's transaction commits.
///
/// `id` is the fact's event id and must be deterministic for the fact. Staging it again while
/// its row is still in the outbox, or relaying it again, records it once. Once the relay has
/// appended and deleted the row, staging the same id again is a new fact and may be appended
/// again: a producer that can retry after that point dedupes on its own authority record.
/// `partition_key` is the mire partition the stream lives in; mire 0.7 has none and ignores it.
/// `payload` must hold only what the stream's readers need: never bodies, credentials, raw errors
/// or plaintext digests, because the event log is never rewritten.
pub struct Staged<'a> {
    pub id: Uuid,
    pub tenant_id: Uuid,
    pub partition_key: &'a str,
    pub stream: &'a str,
    pub category: &'a str,
    /// `None` appends at any version; `Some(0)` requires a new stream.
    pub expected_version: Option<i64>,
    pub event_type: &'a str,
    pub payload: &'a serde_json::Value,
}

#[derive(Debug, thiserror::Error)]
pub enum StageError {
    /// The stream has pending facts bound to another partition or category. A stream name
    /// belongs to exactly one address, and the relay never reroutes a fact.
    #[error("the outbox stream is bound to another partition or category")]
    AddressConflict,
    #[error(transparent)]
    Database(#[from] sqlx::Error),
}

/// Stages `event` in the caller's transaction. A row with the same id already staged is kept as
/// it is.
///
/// Staging holds a lock on the stream until the caller's transaction ends, so a second producer
/// staging to the same stream waits for the first to commit. That keeps staged order equal to
/// commit order, which the relay's per-stream order depends on: a row's `seq` is assigned when it
/// is inserted, not when it commits. Keep the transaction short after staging.
pub async fn stage(
    tx: &mut Transaction<'_, Postgres>,
    event: &Staged<'_>,
) -> Result<(), StageError> {
    sqlx::query!(
        "SELECT pg_advisory_xact_lock(hashtextextended('forest_outbox:' || $1, 0))",
        event.stream,
    )
    .fetch_one(&mut **tx)
    .await?;
    let rebound = sqlx::query_scalar!(
        r#"SELECT EXISTS (
               SELECT 1 FROM forest_outbox
                WHERE stream = $1 AND (partition_key <> $2 OR category <> $3)
           ) AS "rebound!""#,
        event.stream,
        event.partition_key,
        event.category,
    )
    .fetch_one(&mut **tx)
    .await?;
    if rebound {
        return Err(StageError::AddressConflict);
    }
    sqlx::query!(
        r#"WITH staged AS (
               INSERT INTO forest_outbox
                   (id, tenant_id, partition_key, stream, category, expected_version, event_type, payload)
               VALUES ($1, $2, $3, $4, $5, $6, $7, $8)
               ON CONFLICT (id) DO NOTHING
               RETURNING 1
           )
           SELECT pg_notify($9, '') FROM staged"#,
        event.id,
        event.tenant_id,
        event.partition_key,
        event.stream,
        event.category,
        event.expected_version,
        event.event_type,
        event.payload,
        CHANNEL,
    )
    .fetch_optional(&mut **tx)
    .await?;
    Ok(())
}

#[derive(Debug, Clone)]
pub struct Claimed {
    pub id: Uuid,
    pub seq: i64,
    pub partition_key: String,
    pub stream: String,
    pub category: String,
    pub expected_version: Option<i64>,
    pub observed_version: Option<i64>,
    pub event_type: String,
    pub payload: serde_json::Value,
    pub attempts: i32,
}

/// One stream's due rows in staged order, leased to one relay.
#[derive(Debug)]
pub struct Batch {
    pub lease: Uuid,
    pub rows: Vec<Claimed>,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Backlog {
    pub pending: i64,
    pub oldest_pending_seconds: Option<f64>,
    pub parked_streams: i64,
}

#[derive(Debug, Clone)]
pub struct ParkedStream {
    pub stream: String,
    pub id: Uuid,
    pub reason: String,
    pub parked_seconds: f64,
}

#[derive(Debug, Clone)]
pub struct LaggingStream {
    pub stream: String,
    pub pending: i64,
    pub oldest_pending_seconds: f64,
    pub parked: bool,
}

#[derive(Clone)]
pub struct PgOutbox {
    pool: PgPool,
}

impl PgOutbox {
    pub fn new(pool: PgPool) -> Self {
        Self { pool }
    }

    /// Leases up to `limit` rows of one stream whose oldest row is due and not parked, from
    /// `partition` when one is given. Only a stream's oldest row can start a claim, so concurrent
    /// relays never split or reorder a stream.
    pub async fn claim(
        &self,
        partition: Option<&str>,
        limit: i64,
        lease_seconds: f64,
    ) -> Result<Option<Batch>, sqlx::Error> {
        let lease = Uuid::now_v7();
        let rows = sqlx::query_as!(
            Claimed,
            r#"WITH head AS (
                   SELECT o.stream FROM forest_outbox o
                    WHERE o.parked_at IS NULL
                      AND o.next_attempt_at <= clock_timestamp()
                      AND ($4::text IS NULL OR o.partition_key = $4)
                      AND NOT EXISTS (
                          SELECT 1 FROM forest_outbox e WHERE e.stream = o.stream AND e.seq < o.seq)
                    ORDER BY o.next_attempt_at, o.seq
                    FOR UPDATE OF o SKIP LOCKED
                    LIMIT 1
               ),
               batch AS (
                   SELECT o.id FROM forest_outbox o JOIN head h ON o.stream = h.stream
                    ORDER BY o.seq
                    LIMIT $1
               )
               UPDATE forest_outbox o
                  SET attempts = o.attempts + 1,
                      lease = $2,
                      next_attempt_at = clock_timestamp() + make_interval(secs => $3)
                 FROM batch b
                WHERE o.id = b.id
            RETURNING o.id, o.seq, o.partition_key, o.stream, o.category, o.expected_version, o.observed_version, o.event_type, o.payload,
                      o.attempts"#,
            limit,
            lease,
            lease_seconds,
            partition,
        )
        .fetch_all(&self.pool)
        .await?;
        if rows.is_empty() {
            return Ok(None);
        }
        let mut rows = rows;
        rows.sort_by_key(|row| row.seq);
        let batch = Batch { lease, rows };
        Ok(Some(batch))
    }

    /// Deletes rows mire has recorded. Returns how many this lease still held.
    pub async fn acknowledge(&self, lease: Uuid, ids: &[Uuid]) -> Result<u64, sqlx::Error> {
        let done = sqlx::query!(
            "DELETE FROM forest_outbox WHERE lease = $1 AND id = ANY($2)",
            lease,
            ids,
        )
        .execute(&self.pool)
        .await?;
        Ok(done.rows_affected())
    }

    /// Records the stream version an any-version append of the rows `lease` holds is made at.
    /// It must be stored before that append, so a retry knows where an earlier attempt could be.
    /// Returns false when the lease is gone, and then the caller must not append.
    pub async fn observe(&self, lease: Uuid, version: i64) -> Result<bool, sqlx::Error> {
        let observed = sqlx::query!(
            "UPDATE forest_outbox SET observed_version = $2 WHERE lease = $1",
            lease,
            version,
        )
        .execute(&self.pool)
        .await?;
        Ok(observed.rows_affected() > 0)
    }

    /// Hands rows still held by `lease` back for an immediate claim, keeping their order.
    pub async fn unlease(&self, lease: Uuid) -> Result<(), sqlx::Error> {
        sqlx::query!(
            "UPDATE forest_outbox SET lease = NULL, next_attempt_at = clock_timestamp() WHERE lease = $1",
            lease,
        )
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    /// Releases the lease and backs the stream off by `2^attempts` seconds, capped at five
    /// minutes. `reason` is stored, so it must be a fixed description, never provider text.
    pub async fn retry_later(&self, lease: Uuid, reason: &'static str) -> Result<(), sqlx::Error> {
        sqlx::query!(
            r#"UPDATE forest_outbox
                  SET lease = NULL,
                      last_error = $2,
                      next_attempt_at = clock_timestamp()
                          + make_interval(secs => least(300, power(2, least(attempts, 9)))::float8)
                WHERE lease = $1"#,
            lease,
            reason,
        )
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    /// Parks `id`, which blocks its stream until [`PgOutbox::release`]. Other rows of the lease
    /// are released for the next claim. `reason` is stored, so it must be a fixed description.
    pub async fn park(
        &self,
        lease: Uuid,
        id: Uuid,
        reason: &'static str,
    ) -> Result<(), sqlx::Error> {
        sqlx::query!(
            r#"UPDATE forest_outbox
                  SET lease = NULL,
                      last_error = CASE WHEN id = $2 THEN $3 ELSE last_error END,
                      parked_at = CASE WHEN id = $2 THEN clock_timestamp() ELSE parked_at END
                WHERE lease = $1"#,
            lease,
            id,
            reason,
        )
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    /// Unparks a stream after an operator has resolved its conflict.
    pub async fn release(&self, stream: &str) -> Result<u64, sqlx::Error> {
        let released = sqlx::query!(
            r#"UPDATE forest_outbox
                  SET parked_at = NULL, attempts = 0, next_attempt_at = clock_timestamp()
                WHERE stream = $1 AND parked_at IS NOT NULL"#,
            stream,
        )
        .execute(&self.pool)
        .await?;
        Ok(released.rows_affected())
    }

    pub async fn backlog(&self) -> Result<Backlog, sqlx::Error> {
        let row = sqlx::query!(
            r#"SELECT count(*) AS "pending!",
                      extract(epoch FROM clock_timestamp() - min(created_at))::float8 AS oldest_pending_seconds,
                      count(DISTINCT stream) FILTER (WHERE parked_at IS NOT NULL) AS "parked_streams!"
                 FROM forest_outbox"#
        )
        .fetch_one(&self.pool)
        .await?;
        Ok(Backlog {
            pending: row.pending,
            oldest_pending_seconds: row.oldest_pending_seconds,
            parked_streams: row.parked_streams,
        })
    }

    /// The `limit` streams whose oldest staged fact is oldest, for diagnosing a growing backlog.
    pub async fn lagging(&self, limit: i64) -> Result<Vec<LaggingStream>, sqlx::Error> {
        sqlx::query_as!(
            LaggingStream,
            r#"SELECT stream,
                      count(*) AS "pending!",
                      extract(epoch FROM clock_timestamp() - min(created_at))::float8 AS "oldest_pending_seconds!",
                      bool_or(parked_at IS NOT NULL) AS "parked!"
                 FROM forest_outbox
                GROUP BY stream
                ORDER BY min(created_at)
                LIMIT $1"#,
            limit,
        )
        .fetch_all(&self.pool)
        .await
    }

    pub async fn parked(&self, limit: i64) -> Result<Vec<ParkedStream>, sqlx::Error> {
        sqlx::query_as!(
            ParkedStream,
            r#"SELECT stream, id, last_error AS "reason!",
                      extract(epoch FROM clock_timestamp() - parked_at)::float8 AS "parked_seconds!"
                 FROM forest_outbox
                WHERE parked_at IS NOT NULL
                ORDER BY parked_at
                LIMIT $1"#,
            limit,
        )
        .fetch_all(&self.pool)
        .await
    }

    /// A listener on [`CHANNEL`]. It needs a session connection, so it does not work behind a
    /// transaction pooler.
    pub async fn listen(&self) -> Result<PgListener, sqlx::Error> {
        let mut listener = PgListener::connect_with(&self.pool).await?;
        listener.listen(CHANNEL).await?;
        Ok(listener)
    }
}

#[cfg(test)]
#[path = "outbox_tests.rs"]
mod tests;

/// Staging outside a producer's own transaction, for tests of code that consumes the outbox.
#[cfg(any(test, feature = "testing"))]
pub mod testing {
    use sqlx::PgPool;

    use super::{CHANNEL, StageError, Staged, stage};

    pub async fn stage_committed(pool: &PgPool, event: &Staged<'_>) -> Result<(), StageError> {
        let mut tx = pool.begin().await?;
        stage(&mut tx, event).await?;
        Ok(tx.commit().await?)
    }

    /// Inserts a row past `stage`'s checks, as a writer that predates them could have, so the
    /// relay's own defences can be tested.
    pub async fn insert_unchecked(pool: &PgPool, event: &Staged<'_>) -> Result<(), sqlx::Error> {
        sqlx::query!(
            r#"WITH staged AS (
                   INSERT INTO forest_outbox
                       (id, tenant_id, partition_key, stream, category, expected_version, event_type, payload)
                   VALUES ($1, $2, $3, $4, $5, $6, $7, $8)
                   RETURNING 1
               )
               SELECT pg_notify($9, '') FROM staged"#,
            event.id,
            event.tenant_id,
            event.partition_key,
            event.stream,
            event.category,
            event.expected_version,
            event.event_type,
            event.payload,
            CHANNEL,
        )
        .fetch_optional(pool)
        .await?;
        Ok(())
    }
}
