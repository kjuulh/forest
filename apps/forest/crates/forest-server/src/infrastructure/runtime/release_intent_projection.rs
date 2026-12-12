use std::{collections::BTreeSet, time::Duration};

use anyhow::Context;
use chrono::{DateTime, Utc};
use mire::{
    CommittedCursor, Event, EventStore, ExpectedVersion, HandledEvent, ProjectionHandle,
    ProjectionRunner, TransactionalBatchEventHandler,
};
use notmad::{Component, ComponentInfo, MadError};
use opentelemetry::{
    KeyValue, global,
    metrics::{Gauge, Meter},
};
use sqlx::{PgConnection, PgPool};
use tokio::time::{MissedTickBehavior, interval};
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

use crate::{
    State,
    domains::release_intent_display::{CATEGORY, DisplayNotice, DisplayNoticeCategory},
    observability::projection_freshness::{Mode, ProjectionRegistry, Registration},
    persistence::projections::release_intent_lookup::{BATCH, refresh, scan_keys},
};

pub(crate) const NAME: &str = "release_intent_display";
const ACTIVATE_LOCK: i64 = 0x4652_4d50_524f_4a01;

#[derive(Clone)]
pub(crate) struct ReleaseIntentProjection {
    writer: EventStore,
    source: PgPool,
    target: i64,
    activate: bool,
    registry: ProjectionRegistry,
    runner_up: Gauge<u64>,
}

impl ReleaseIntentProjection {
    pub(crate) fn new(state: &State, target: i64, activate: bool, meter: Option<Meter>) -> Self {
        let pool = |max_connections, options| {
            sqlx::postgres::PgPoolOptions::new()
                .max_connections(max_connections)
                .acquire_timeout(Duration::from_secs(1))
                .connect_lazy_with(options)
        };
        let options = state
            .db
            .connect_options()
            .as_ref()
            .clone()
            .options([("statement_timeout", "3000"), ("lock_timeout", "1000")]);
        let meter = meter.unwrap_or_else(|| global::meter("forest-server.projections"));
        Self {
            writer: EventStore::new(pool(6, options.clone())),
            source: pool(
                2,
                options.options([("default_transaction_read_only", "on")]),
            ),
            target,
            activate,
            registry: state.projections.clone(),
            runner_up: meter.u64_gauge("forest.projection.runner_up").build(),
        }
    }

    async fn run_generations(&self, cancel: CancellationToken) -> anyhow::Result<()> {
        let requested = registration(self.target);
        sqlx::query(
            "INSERT INTO forest_release_projection_generation (generation, subscription_id)
             VALUES ($1,$2) ON CONFLICT (generation) DO NOTHING",
        )
        .bind(self.target)
        .bind(&requested.subscription)
        .execute(self.writer.pool())
        .await?;
        let active: Option<i64> = sqlx::query_scalar(
            "SELECT generation FROM forest_release_projection_generation WHERE active",
        )
        .fetch_optional(self.writer.pool())
        .await?;
        let mut jobs = tokio::task::JoinSet::new();
        for reg in [
            Some(requested),
            active
                .filter(|&generation| generation != self.target)
                .map(registration),
        ]
        .into_iter()
        .flatten()
        {
            let worker = self.clone();
            let cancel = cancel.child_token();
            jobs.spawn(async move {
                let result = worker.run_generation(&reg, cancel).await;
                worker.registry.unregister(&reg);
                worker.record_runner(&reg, false);
                if let Err(error) = result {
                    tracing::error!(generation = reg.generation, %error, "release intent projection unavailable; reads remain authoritative");
                }
            });
        }
        while let Some(join) = jobs.join_next().await {
            join?;
        }
        Ok(())
    }

    async fn run_generation(
        &self,
        reg: &Registration,
        cancel: CancellationToken,
    ) -> anyhow::Result<()> {
        let runner = ProjectionRunner::builder(self.writer.clone())
            .subscribe_transactional_batch(
                &reg.subscription,
                Refresh {
                    generation: reg.generation,
                    source: self.source.clone(),
                },
            )
            .batch_size(BATCH)
            .max_batch_bytes(16 * 1024)
            .idle_backstop_interval(Duration::from_secs(2))
            .shutdown_grace(Duration::from_secs(2))
            .build();
        let projection = runner
            .projection(&reg.subscription)
            .context("registered release projection missing")?;
        self.register(reg, projection.clone());
        let mut task = tokio::spawn(runner.run(cancel.child_token()));
        let mut stats = interval(Duration::from_secs(2));
        stats.set_missed_tick_behavior(MissedTickBehavior::Skip);
        let mut backfill = interval(Duration::from_millis(250));
        backfill.set_missed_tick_behavior(MissedTickBehavior::Skip);
        let mut scan_pending = reg.generation == self.target;
        let mut observed = None;
        loop {
            tokio::select! {
                result = &mut task => return result?,
                _ = cancel.cancelled() => return task.await?,
                _ = stats.tick() => {
                    if let Err(error) = self.advance_readiness(reg, &projection, &mut observed).await {
                        self.registry.observe(reg, Mode::Building, false);
                        self.record_runner(reg, false);
                        tracing::warn!(generation = reg.generation, %error, "release intent projection sample failed");
                    }
                }
                _ = backfill.tick(), if scan_pending => {
                    match self.backfill(reg).await {
                        Ok(done) => scan_pending = !done,
                        Err(error) => tracing::warn!(generation = reg.generation, %error, "release intent projection backfill batch failed"),
                    }
                }
            }
        }
    }

    /// The row lock serializes scanners of this generation across replicas.
    /// A crash rolls back both the current chunk and its scan cursor.
    async fn backfill(&self, reg: &Registration) -> anyhow::Result<bool> {
        let mut scope = self.writer.begin_transaction().await?;
        let row: Option<(Option<Uuid>, bool)> = sqlx::query_as(
            "SELECT scan_after_intent, scan_complete FROM forest_release_projection_generation
             WHERE generation = $1 FOR UPDATE SKIP LOCKED",
        )
        .bind(reg.generation)
        .fetch_optional(&mut **scope.tx())
        .await?;
        let Some((after, complete)) = row else {
            return Ok(false);
        };
        if complete {
            return Ok(true);
        }
        let (keys, end) = scan_keys(&self.source, after).await?;
        if let Some(end) = end {
            refresh(reg.generation, &self.source, scope.tx(), keys).await?;
            sqlx::query("UPDATE forest_release_projection_generation SET scan_after_intent = $2 WHERE generation = $1")
                .bind(reg.generation).bind(end).execute(&mut **scope.tx()).await?;
        } else {
            scope
                .append(
                    &format!("{CATEGORY}-barrier-{}", reg.generation),
                    CATEGORY,
                    ExpectedVersion::NoStream,
                    &[Event::new(DisplayNotice::GenerationBarrier {
                        generation: reg.generation,
                    })],
                )
                .await?;
            let mut events = scope.take_committed_events();
            let barrier = events.pop().context("missing barrier position")?;
            sqlx::query(
                "UPDATE forest_release_projection_generation
                 SET scan_complete = true, barrier_xid = $2::text::xid8, barrier_position = $3 WHERE generation = $1",
            ).bind(reg.generation).bind(barrier.transaction_id.to_string()).bind(barrier.global_position)
            .execute(&mut **scope.tx()).await?;
        }
        scope.commit().await?;
        Ok(end.is_none())
    }

    fn register(&self, reg: &Registration, projection: ProjectionHandle) {
        self.record_runner(reg, false);
        self.registry.register(reg, projection);
    }

    fn record_runner(&self, reg: &Registration, up: bool) {
        self.runner_up.record(
            u64::from(up),
            &[
                KeyValue::new("projection", reg.name),
                KeyValue::new("generation", reg.generation),
            ],
        );
    }

    async fn advance_readiness(
        &self,
        reg: &Registration,
        projection: &ProjectionHandle,
        observed: &mut Option<GenerationReadiness>,
    ) -> anyhow::Result<()> {
        let state: Generation = sqlx::query_as(
            "SELECT active, scan_complete, ready_at, barrier_xid::text, barrier_position
             FROM forest_release_projection_generation WHERE generation = $1",
        )
        .bind(reg.generation)
        .fetch_one(self.writer.pool())
        .await?;
        let mut mode = state.mode();
        let sample = tokio::time::timeout(Duration::from_secs(1), projection.progress()).await??;
        let barrier = state.barrier()?;
        let checkpoint = sample.as_ref().map(|sample| CommittedCursor {
            transaction_id: sample.transaction_id,
            global_position: sample.global_position,
        });
        let covers_barrier = matches!((checkpoint, barrier), (Some(checkpoint), Some(barrier)) if checkpoint >= barrier);
        let readiness = GenerationReadiness {
            scan_complete: state.scan_complete,
            ready_at: state.ready_at,
            active: state.active,
            checkpoint_vs_barrier: match (checkpoint, barrier) {
                (_, None) => "no_barrier",
                (None, Some(_)) => "no_checkpoint",
                _ if covers_barrier => "covered",
                (Some(_), Some(_)) => "behind",
            },
        };
        if observed.as_ref() != Some(&readiness) {
            tracing::info!(
                projection = reg.name,
                generation = reg.generation,
                scan_complete = readiness.scan_complete,
                ready_at = ?readiness.ready_at,
                active = readiness.active,
                checkpoint_vs_barrier = readiness.checkpoint_vs_barrier,
                ?checkpoint,
                ?barrier,
                "release projection generation state"
            );
            *observed = Some(readiness);
        }
        if sample.is_some() {
            if state.ready_at.is_none() && covers_barrier {
                sqlx::query("UPDATE forest_release_projection_generation SET ready_at = clock_timestamp() WHERE generation = $1 AND ready_at IS NULL")
                    .bind(reg.generation).execute(self.writer.pool()).await?;
                mode = Mode::Shadow;
            } else if mode == Mode::Shadow
                && self.activate
                && reg.generation == self.target
                && self.registry.has_parity(reg)
                && activate(self.writer.pool(), reg.generation).await?
            {
                mode = Mode::Active;
            }
        }
        self.registry.observe(reg, mode, sample.is_some());
        self.record_runner(reg, sample.is_some());
        Ok(())
    }
}

impl Component for ReleaseIntentProjection {
    fn info(&self) -> ComponentInfo {
        "forest-server/release-intent-projection".into()
    }

    async fn run(&self, cancel: CancellationToken) -> Result<(), MadError> {
        let mut worker = self.clone();
        let connect = async {
            let url =
                std::env::var("NATS_URL").unwrap_or_else(|_| "nats://localhost:4222".to_owned());
            tokio::time::timeout(Duration::from_secs(2), mire_async_nats::connect(url)).await
        };
        let remote = tokio::select! {
            result = connect => result,
            _ = cancel.cancelled() => return Ok(()),
        };
        if let Ok(Ok(client)) = remote {
            worker.writer = worker.writer.with_projection_notifier(
                mire::NatsProjectionNotifier::new(client)
                    .with_subject_prefix("forest.release.projection"),
                mire::ProjectionWakeSettings {
                    local: true,
                    remote: true,
                },
            );
        } else {
            tracing::warn!(
                "release projection remote wakes unavailable; using checkpoint backstop"
            );
        }
        if let Err(error) = worker.run_generations(cancel.clone()).await {
            self.record_runner(&registration(self.target), false);
            tracing::error!(%error, "release intent projection unavailable; reads remain authoritative");
        }
        cancel.cancelled().await;
        Ok(())
    }
}

#[derive(sqlx::FromRow)]
struct Generation {
    active: bool,
    scan_complete: bool,
    ready_at: Option<DateTime<Utc>>,
    barrier_xid: Option<String>,
    barrier_position: Option<i64>,
}

#[derive(PartialEq, Eq)]
struct GenerationReadiness {
    scan_complete: bool,
    ready_at: Option<DateTime<Utc>>,
    active: bool,
    checkpoint_vs_barrier: &'static str,
}

impl Generation {
    fn mode(&self) -> Mode {
        if self.active {
            Mode::Active
        } else if self.ready_at.is_some() {
            Mode::Shadow
        } else {
            Mode::Building
        }
    }

    fn barrier(&self) -> anyhow::Result<Option<CommittedCursor>> {
        self.barrier_xid
            .as_deref()
            .zip(self.barrier_position)
            .map(|(xid, global_position)| {
                Ok(CommittedCursor {
                    transaction_id: xid.parse()?,
                    global_position,
                })
            })
            .transpose()
    }
}

pub(crate) fn registration(generation: i64) -> Registration {
    Registration {
        name: NAME,
        generation,
        subscription: format!("forest-release-view-v1-{generation}"),
    }
}

async fn activate(pool: &PgPool, generation: i64) -> sqlx::Result<bool> {
    let mut tx = pool.begin().await?;
    sqlx::query("SELECT pg_advisory_xact_lock($1)")
        .bind(ACTIVATE_LOCK)
        .execute(&mut *tx)
        .await?;
    let existing: Option<i64> = sqlx::query_scalar(
        "SELECT generation FROM forest_release_projection_generation WHERE active",
    )
    .fetch_optional(&mut *tx)
    .await?;
    if existing.is_some_and(|existing| existing >= generation) {
        return Ok(existing == Some(generation));
    }
    if let Some(existing) = existing {
        sqlx::query(
            "UPDATE forest_release_projection_generation SET active = false WHERE generation = $1",
        )
        .bind(existing)
        .execute(&mut *tx)
        .await?;
    }
    let activated = sqlx::query("UPDATE forest_release_projection_generation SET active = true WHERE generation = $1 AND ready_at IS NOT NULL")
        .bind(generation).execute(&mut *tx).await?.rows_affected() != 0;
    if activated {
        tx.commit().await?;
    }
    Ok(activated)
}

struct Refresh {
    generation: i64,
    source: PgPool,
}

impl TransactionalBatchEventHandler for Refresh {
    type Aggregate = DisplayNoticeCategory;

    async fn handle_batch(
        &self,
        events: Vec<HandledEvent<DisplayNotice>>,
        conn: &mut PgConnection,
    ) -> anyhow::Result<()> {
        let keys: BTreeSet<_> = events
            .into_iter()
            .filter_map(|event| match event.event {
                DisplayNotice::IntentDisplayChanged(key) => Some(key),
                DisplayNotice::GenerationBarrier { .. } => None,
            })
            .collect();
        if !keys.is_empty() {
            refresh(self.generation, &self.source, conn, keys).await?;
        }
        Ok(())
    }
}

#[cfg(test)]
#[path = "release_intent_projection_tests.rs"]
mod tests;
