use std::{collections::BTreeSet, sync::Arc};

use forest_infrastructure::ports::mire_append::{
    AppendEvent, AppendOutcome, MireAppend, StreamAddress,
};
use forest_persistence::outbox::{Backlog, Batch, Claimed, PgOutbox};
use opentelemetry::{
    global,
    metrics::{Counter, Gauge, Meter},
};

pub mod cron;
pub mod wake;

const BATCH: i64 = 100;
const LEASE_SECONDS: f64 = 30.0;
/// Batches one drain relays before it records the backlog and returns, so the age gauge is
/// sampled even while staging keeps pace with the relay.
const BATCHES_PER_PASS: usize = 200;

/// The event types producers stage. mire records an event type as a `&'static str`, so each
/// producer registers its types when the relay is built; a row with any other type is parked.
#[derive(Clone, Default)]
pub struct EventTypes(Arc<BTreeSet<&'static str>>);

impl EventTypes {
    pub fn new(types: impl IntoIterator<Item = &'static str>) -> Self {
        Self(Arc::new(types.into_iter().collect()))
    }

    fn resolve(&self, event_type: &str) -> Option<&'static str> {
        self.0.get(event_type).copied()
    }
}

#[derive(Clone)]
struct Metrics {
    oldest_pending: Gauge<f64>,
    pending: Gauge<u64>,
    parked_streams: Gauge<u64>,
    appended: Counter<u64>,
    retried: Counter<u64>,
    parked: Counter<u64>,
}

impl Metrics {
    fn new(meter: &Meter) -> Self {
        Self {
            oldest_pending: meter
                .f64_gauge("forest.outbox.oldest_pending_age")
                .with_unit("s")
                .with_description("Age of the oldest staged fact not yet in mire")
                .build(),
            pending: meter
                .u64_gauge("forest.outbox.pending")
                .with_description("Staged facts not yet in mire, parked ones included")
                .build(),
            parked_streams: meter
                .u64_gauge("forest.outbox.parked_streams")
                .with_description(
                    "Streams stopped behind a parked fact until an operator releases them",
                )
                .build(),
            appended: meter
                .u64_counter("forest.outbox.appended")
                .with_description("Facts this relay appended to mire")
                .build(),
            retried: meter
                .u64_counter("forest.outbox.retries")
                .with_description("Batches put back after a failed append")
                .build(),
            parked: meter
                .u64_counter("forest.outbox.parked")
                .with_description("Facts parked after a conflict or an unknown event type")
                .build(),
        }
    }

    fn record(&self, backlog: &Backlog) {
        self.oldest_pending
            .record(backlog.oldest_pending_seconds.unwrap_or(0.0), &[]);
        self.pending.record(backlog.pending.max(0) as u64, &[]);
        self.parked_streams
            .record(backlog.parked_streams.max(0) as u64, &[]);
    }
}

#[derive(Debug, PartialEq, Eq)]
pub enum Relayed {
    Idle,
    Appended(usize),
    Retrying,
    Parked,
    LeaseLost,
}

/// Appends staged facts to mire one stream batch at a time, in staged order. A conflict or an
/// unknown event type parks the stream's oldest fact and stops that stream only.
#[derive(Clone)]
pub struct OutboxRelay {
    outbox: PgOutbox,
    mire: MireAppend,
    types: EventTypes,
    partition: Option<String>,
    metrics: Metrics,
}

impl OutboxRelay {
    pub fn new(outbox: PgOutbox, mire: MireAppend, types: EventTypes) -> Self {
        Self::with_meter(outbox, mire, types, &global::meter("forest.outbox"))
    }

    pub fn with_meter(
        outbox: PgOutbox,
        mire: MireAppend,
        types: EventTypes,
        meter: &Meter,
    ) -> Self {
        Self {
            outbox,
            mire,
            types,
            partition: None,
            metrics: Metrics::new(meter),
        }
    }

    pub fn for_partition(mut self, partition: impl Into<String>) -> Self {
        self.partition = Some(partition.into());
        self
    }

    pub async fn handle(&self) -> anyhow::Result<Relayed> {
        match self
            .outbox
            .claim(self.partition.as_deref(), BATCH, LEASE_SECONDS)
            .await?
        {
            Some(batch) => self.relay(&batch).await,
            None => Ok(Relayed::Idle),
        }
    }

    async fn relay(&self, batch: &Batch) -> anyhow::Result<Relayed> {
        let events = self.appendable(&batch.rows);
        let Some(head) = batch.rows.first() else {
            return Ok(Relayed::Idle);
        };
        if events.is_empty() {
            return self.park(batch, head, "unknown event type").await;
        }
        let at = match self.version_for(batch, head).await {
            Ok(Some(at)) => at,
            Ok(None) => return Ok(Relayed::LeaseLost),
            Err(error) => return self.back_off(batch, head, &error).await,
        };
        match self.mire.append(address(head), at, &events).await {
            Ok(AppendOutcome::Recorded { appended }) => {
                let ids: Vec<_> = events.iter().map(|event| event.id).collect();
                self.outbox.acknowledge(batch.lease, &ids).await?;
                self.metrics.appended.add(appended as u64, &[]);
                match batch.rows.get(events.len()) {
                    Some(next) if !same_address(head, next) => {
                        self.park(batch, next, "stream address changed").await?;
                    }
                    _ => self.outbox.unlease(batch.lease).await?,
                }
                Ok(Relayed::Appended(events.len()))
            }
            Ok(AppendOutcome::Conflict { recorded }) => {
                self.settle_conflict(batch, &events, recorded).await
            }
            Err(error) => self.back_off(batch, head, &error).await,
        }
    }

    /// Acknowledges the part of the batch an earlier attempt recorded, then decides by the first
    /// fact not yet in mire, whatever the batch began with: a fact with its own expected version
    /// parks; an any-version fact retries at the stream's new version.
    async fn settle_conflict(
        &self,
        batch: &Batch,
        events: &[AppendEvent<'_>],
        recorded: usize,
    ) -> anyhow::Result<Relayed> {
        let done: Vec<_> = events[..recorded].iter().map(|event| event.id).collect();
        self.outbox.acknowledge(batch.lease, &done).await?;
        let next = &batch.rows[recorded];
        if next.expected_version.is_some() {
            return self.park(batch, next, "expected version conflict").await;
        }
        match self.mire.version(address(next)).await {
            Ok(version) => {
                if self.outbox.observe(batch.lease, version).await? {
                    self.outbox.unlease(batch.lease).await?;
                }
                Ok(Relayed::Retrying)
            }
            Err(error) => self.back_off(batch, next, &error).await,
        }
    }

    /// An any-version row is appended at the version observed before its first attempt, recorded
    /// on the row: a relay whose lease expired mid-append then conflicts and finds the other
    /// relay's write instead of appending a second copy, and a retry searches only after it.
    /// `None` when the lease was lost before the version could be recorded.
    async fn version_for(&self, batch: &Batch, head: &Claimed) -> anyhow::Result<Option<i64>> {
        if let Some(version) = head.expected_version.or(head.observed_version) {
            return Ok(Some(version));
        }
        let version = self.mire.version(address(head)).await?;
        let held = self.outbox.observe(batch.lease, version).await?;
        Ok(held.then_some(version))
    }

    async fn park(
        &self,
        batch: &Batch,
        head: &Claimed,
        reason: &'static str,
    ) -> anyhow::Result<Relayed> {
        tracing::warn!(stream = %head.stream, id = %head.id, reason, "outbox stream parked");
        self.outbox.park(batch.lease, head.id, reason).await?;
        self.metrics.parked.add(1, &[]);
        Ok(Relayed::Parked)
    }

    async fn back_off(
        &self,
        batch: &Batch,
        head: &Claimed,
        error: &(dyn std::fmt::Display + Sync),
    ) -> anyhow::Result<Relayed> {
        tracing::warn!(stream = %head.stream, %error, "outbox append failed; backing off");
        self.outbox
            .retry_later(batch.lease, "mire append failed")
            .await?;
        self.metrics.retried.add(1, &[]);
        Ok(Relayed::Retrying)
    }

    /// Relays until nothing is due or a pass's bound is reached, then records the backlog.
    pub async fn drain(&self) -> anyhow::Result<usize> {
        let mut appended = 0;
        for _ in 0..BATCHES_PER_PASS {
            match self.handle().await? {
                Relayed::Idle => break,
                Relayed::Appended(n) => appended += n,
                Relayed::Retrying | Relayed::Parked | Relayed::LeaseLost => {}
            }
        }
        self.record_backlog().await?;
        Ok(appended)
    }

    pub async fn record_backlog(&self) -> anyhow::Result<()> {
        self.metrics.record(&self.outbox.backlog().await?);
        Ok(())
    }

    async fn drain_logged(&self) {
        if let Err(error) = self.drain().await {
            tracing::error!(error = %format!("{error:#}"), "outbox relay pass failed");
        }
    }

    /// The leading rows one append can carry: one address, known event types, and expected
    /// versions that follow from the first row's.
    fn appendable<'a>(&self, rows: &'a [Claimed]) -> Vec<AppendEvent<'a>> {
        let Some(head) = rows.first() else {
            return Vec::new();
        };
        let base = head.expected_version;
        rows.iter()
            .enumerate()
            .take_while(|(_, row)| same_address(head, row))
            .take_while(|(at, row)| match (base, row.expected_version) {
                (_, None) => true,
                (Some(base), Some(expected)) => expected == base + *at as i64,
                (None, Some(_)) => false,
            })
            .map_while(|(_, row)| {
                Some(AppendEvent {
                    id: row.id,
                    event_type: self.types.resolve(&row.event_type)?,
                    payload: &row.payload,
                })
            })
            .collect()
    }
}

/// A stream name is bound to one partition and category. `stage` refuses a fact for another
/// address while the stream has pending facts; a row that still differs is parked, never
/// rerouted.
fn same_address(a: &Claimed, b: &Claimed) -> bool {
    a.partition_key == b.partition_key && a.category == b.category
}

fn address(row: &Claimed) -> StreamAddress<'_> {
    StreamAddress {
        partition: &row.partition_key,
        stream: &row.stream,
        category: &row.category,
    }
}

#[cfg(test)]
#[path = "tests.rs"]
mod tests;
