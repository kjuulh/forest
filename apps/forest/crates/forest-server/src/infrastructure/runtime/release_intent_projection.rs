use std::{
    collections::{BTreeMap, BTreeSet},
    future::Future,
    sync::{Arc, Mutex},
    time::Duration,
};

use anyhow::Context;
use chrono::{DateTime, Utc};
use futures::StreamExt;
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
use tokio::{
    task::JoinSet,
    time::{MissedTickBehavior, interval, timeout},
};
use tokio_util::{sync::CancellationToken, task::AbortOnDropHandle};
use uuid::Uuid;

use forest_domain::releases::projection_settings::{Overrides, Plan, Snapshot};
use forest_infrastructure::ports::projection_settings_wake::wake_subject;
use forest_persistence::repositories::projection_settings;

use crate::{
    State,
    domains::release_intent_display::{CATEGORY, DisplayNotice, DisplayNoticeCategory},
    observability::projection_freshness::{Mode, ProjectionRegistry, Registration},
    persistence::projections::release_intent_lookup::{BATCH, refresh, scan_keys},
};

pub(crate) const NAME: &str = "release_intent_display";

#[derive(Clone)]
pub(crate) struct ReleaseIntentProjection {
    worker: Worker,
    nats: async_nats::Client,
    subject: String,
}

#[derive(Clone)]
struct Worker {
    writer: EventStore,
    source: PgPool,
    activation: Arc<Mutex<Option<i64>>>,
    overrides: Overrides,
    registry: ProjectionRegistry,
    runner_up: Gauge<u64>,
}

impl ReleaseIntentProjection {
    pub(crate) fn new(state: &State, overrides: Overrides, meter: Option<Meter>) -> Self {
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
        state.projections.set_overrides(overrides);
        state.projections.force_strong(true);
        Self {
            worker: Worker {
                writer: EventStore::new(pool(6, options.clone())),
                source: pool(
                    2,
                    options.options([("default_transaction_read_only", "on")]),
                ),
                activation: Arc::default(),
                overrides,
                registry: state.projections.clone(),
                runner_up: meter.u64_gauge("forest.projection.runner_up").build(),
            },
            nats: state.nats.clone(),
            subject: wake_subject(&state.config.external_host),
        }
    }
}

impl Worker {
    fn request_activation(&self, revision: Option<i64>) {
        *self.activation.lock().expect("activation request poisoned") = revision;
    }

    async fn supervise(self, mut wakes: Option<async_nats::Subscriber>, cancel: CancellationToken) {
        self.registry.force_strong(true);
        let worker = &self;
        let mut running = BTreeMap::new();
        let mut healthy = true;
        let mut tick = interval(Duration::from_secs(2));
        tick.set_missed_tick_behavior(MissedTickBehavior::Skip);
        while !cancel.is_cancelled() {
            let snapshot = tokio::select! {
                biased;
                _ = cancel.cancelled() => break,
                _ = tick.tick() => sample_settings(&worker.writer, &mut healthy).await,
                wake = async { wakes.as_mut().expect("wake stream present").next().await }, if wakes.is_some() => {
                    if wake.is_none() {
                        wakes = None;
                        continue;
                    }
                    sample_settings(&worker.writer, &mut healthy).await
                }
            };
            running.retain(|&generation, run: &mut Running| match run.task.try_join_next() {
                None => true,
                Some(result) => {
                    if let Err(error) = result {
                        tracing::warn!(generation, %error, "release projection worker stopped unexpectedly");
                    }
                    worker.unregister(generation);
                    false
                }
            });
            let plan =
                snapshot.map(|snapshot| (snapshot.revision, worker.overrides.plan(snapshot)));
            let wanted = worker.wanted(plan.map(|(_, plan)| plan), &running).await;
            if !running.keys().eq(wanted.keys()) {
                worker.registry.force_strong(true);
                worker.request_activation(None);
                let stale: Vec<_> = running
                    .keys()
                    .filter(|generation| !wanted.contains_key(*generation))
                    .copied()
                    .collect();
                for generation in stale {
                    if let Some(run) = running.remove(&generation) {
                        stop_worker(worker, run, generation).await;
                    }
                }
                for (&generation, &kind) in &wanted {
                    running
                        .entry(generation)
                        .or_insert_with(|| worker.start(generation, kind, &cancel));
                }
            }
            worker.request_activation(
                plan.and_then(|(revision, plan)| plan.values.activate.then_some(revision)),
            );
            worker
                .registry
                .force_strong(plan.is_none_or(|(_, plan)| plan.strong_reads));
        }
        worker.registry.force_strong(true);
        worker.request_activation(None);
        for (generation, run) in std::mem::take(&mut running) {
            stop_worker(worker, run, generation).await;
        }
    }

    /// The requested generation, and with no settings recorded also the generation that already
    /// holds the active pointer, which keeps serving while the requested one rebuilds.
    async fn wanted(
        &self,
        plan: Option<Plan>,
        running: &BTreeMap<i64, Running>,
    ) -> BTreeMap<i64, Kind> {
        let target = plan.and_then(|plan| plan.values.generation);
        let mut wanted: BTreeMap<_, _> = target
            .map(|generation| (generation, Kind::Target))
            .into_iter()
            .collect();
        if plan.is_some_and(|plan| plan.keep_active) {
            match active_generation(self.writer.pool()).await {
                Ok(Some(active)) if Some(active) != target => {
                    wanted.insert(active, Kind::Active);
                }
                Ok(_) => {}
                Err(error) => {
                    tracing::warn!(%error, "release projection active generation unavailable; keeping running workers");
                    for (&generation, run) in running {
                        if Some(generation) != target {
                            wanted.insert(generation, run.kind);
                        }
                    }
                }
            }
        }
        wanted
    }

    fn start(&self, generation: i64, kind: Kind, cancel: &CancellationToken) -> Running {
        let stop = cancel.child_token();
        let mut task = JoinSet::new();
        let worker = self.clone();
        let token = stop.clone();
        task.spawn(async move {
            let result = match kind {
                Kind::Target => worker.run_target(generation, token).await,
                Kind::Active => {
                    worker
                        .run_generation(&registration(generation), token)
                        .await
                }
            };
            if let Err(error) = result {
                tracing::warn!(generation, %error, "release projection worker stopped");
            }
        });
        Running { stop, task, kind }
    }
}

#[derive(Clone, Copy)]
enum Kind {
    Target,
    Active,
}

struct Running {
    stop: CancellationToken,
    task: JoinSet<()>,
    kind: Kind,
}

async fn active_generation(pool: &PgPool) -> sqlx::Result<Option<i64>> {
    sqlx::query_scalar("SELECT generation FROM forest_release_projection_generation WHERE active")
        .fetch_optional(pool)
        .await
}

async fn sample_settings(writer: &EventStore, healthy: &mut bool) -> Option<Snapshot> {
    let result = match timeout(Duration::from_secs(1), projection_settings::load(writer)).await {
        Ok(Ok(snapshot)) => Ok(snapshot),
        Ok(Err(error)) => Err(error.to_string()),
        Err(_) => Err("timed out".to_owned()),
    };
    match (result, *healthy) {
        (Ok(snapshot), true) => Some(snapshot),
        (Ok(snapshot), false) => {
            *healthy = true;
            tracing::info!("release projection settings readable again");
            Some(snapshot)
        }
        (Err(error), true) => {
            *healthy = false;
            tracing::warn!(%error, "release projection settings unavailable; using authoritative reads until they are readable");
            None
        }
        (Err(_), false) => None,
    }
}

async fn stop_worker(worker: &Worker, mut run: Running, generation: i64) {
    run.stop.cancel();
    if timeout(Duration::from_secs(5), run.task.join_next())
        .await
        .is_err()
    {
        run.task.shutdown().await;
    }
    worker.unregister(generation);
}

impl Worker {
    async fn run_target(&self, generation: i64, cancel: CancellationToken) -> anyhow::Result<()> {
        let requested = registration(generation);
        let mut tx = self.writer.pool().begin().await?;
        projection_settings::lock(&mut tx).await?;
        let current = projection_settings::load_locked(&mut tx).await?;
        if self.overrides.resolve(current).generation != Some(generation) {
            return Ok(());
        }
        sqlx::query(
            "INSERT INTO forest_release_projection_generation (generation, subscription_id)
             VALUES ($1,$2) ON CONFLICT (generation) DO NOTHING",
        )
        .bind(generation)
        .bind(&requested.subscription)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        self.run_generation(&requested, cancel).await
    }

    fn unregister(&self, generation: i64) {
        let reg = registration(generation);
        self.registry.unregister(&reg);
        self.record_runner(&reg, false);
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
        let mut task = AbortOnDropHandle::new(tokio::spawn(runner.run(cancel.child_token())));
        let mut stats = interval(Duration::from_secs(2));
        stats.set_missed_tick_behavior(MissedTickBehavior::Skip);
        let mut backfill = interval(Duration::from_millis(250));
        backfill.set_missed_tick_behavior(MissedTickBehavior::Skip);
        let mut scan_pending = true;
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
        let revision = *self.activation.lock().expect("activation request poisoned");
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
        let step = Readiness {
            mode,
            sampled: sample.is_some(),
            ready_at: state.ready_at.is_some(),
            scan_complete: state.scan_complete,
            covers_barrier,
        }
        .step();
        if step.mark_ready {
            sqlx::query("UPDATE forest_release_projection_generation SET ready_at = clock_timestamp() WHERE generation = $1 AND ready_at IS NULL")
                .bind(reg.generation).execute(self.writer.pool()).await?;
            mode = Mode::Shadow;
        } else if step.may_cut_over
            && self.registry.has_parity(reg)
            && let Some(revision) = revision
            && activate(
                self.writer.pool(),
                reg.generation,
                revision,
                self.overrides,
                fresh_checkpoint(projection),
            )
            .await?
        {
            mode = Mode::Active;
        }
        self.registry.observe(reg, mode, step.advertise);
        self.record_runner(reg, sample.is_some());
        Ok(())
    }
}

impl Component for ReleaseIntentProjection {
    fn info(&self) -> ComponentInfo {
        "forest-server/release-intent-projection".into()
    }

    async fn run(&self, cancel: CancellationToken) -> Result<(), MadError> {
        let mut worker = self.worker.clone();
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
        let wakes = timeout(
            Duration::from_secs(1),
            self.nats.subscribe(self.subject.clone()),
        )
        .await
        .ok()
        .and_then(Result::ok);
        worker.supervise(wakes, cancel).await;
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

/// One sample of a generation's state. A generation serves, and is cut over to, only while
/// its scan is complete and the checkpoint just sampled still covers its barrier: `ready_at`
/// records that it once did, and a checkpoint reset can put it behind again.
struct Readiness {
    mode: Mode,
    sampled: bool,
    ready_at: bool,
    scan_complete: bool,
    covers_barrier: bool,
}

#[derive(Debug, PartialEq, Eq)]
struct Step {
    mark_ready: bool,
    may_cut_over: bool,
    advertise: bool,
}

impl Readiness {
    fn step(&self) -> Step {
        let current = self.sampled && self.scan_complete && self.covers_barrier;
        Step {
            mark_ready: current && !self.ready_at,
            may_cut_over: current && self.ready_at && self.mode == Mode::Shadow,
            advertise: self.sampled && (self.mode != Mode::Active || current),
        }
    }
}

/// Locks the generation's row and reads the checkpoint after the lock: ready means the scan is
/// complete and that checkpoint is at or past the barrier.
async fn still_ready(
    tx: &mut PgConnection,
    generation: i64,
    checkpoint: impl Future<Output = anyhow::Result<Option<CommittedCursor>>>,
) -> anyhow::Result<bool> {
    let target: Option<Generation> = sqlx::query_as(
        "SELECT active, scan_complete, ready_at, barrier_xid::text, barrier_position
         FROM forest_release_projection_generation WHERE generation = $1 FOR UPDATE",
    )
    .bind(generation)
    .fetch_optional(&mut *tx)
    .await?;
    let Some(target) = target else {
        return Ok(false);
    };
    let barrier = target.barrier()?;
    let checkpoint = checkpoint.await?;
    Ok(target.scan_complete
        && target.ready_at.is_some()
        && matches!((checkpoint, barrier), (Some(checkpoint), Some(barrier)) if checkpoint >= barrier))
}

async fn fresh_checkpoint(
    projection: &ProjectionHandle,
) -> anyhow::Result<Option<CommittedCursor>> {
    let sample = tokio::time::timeout(Duration::from_secs(1), projection.progress()).await??;
    Ok(sample.map(|sample| CommittedCursor {
        transaction_id: sample.transaction_id,
        global_position: sample.global_position,
    }))
}

pub(crate) fn registration(generation: i64) -> Registration {
    Registration {
        name: NAME,
        generation,
        subscription: format!("forest-release-view-v1-{generation}"),
    }
}

/// Moves the active pointer to `generation` under the settings lock, and only while the
/// generation is still ready now: its row is locked and re-read, and `checkpoint` is awaited
/// after the lock, so a sample taken before the lock (stale by a checkpoint reset, say) cannot
/// move the pointer off a healthy generation.
async fn activate(
    pool: &PgPool,
    generation: i64,
    revision: i64,
    overrides: Overrides,
    checkpoint: impl Future<Output = anyhow::Result<Option<CommittedCursor>>>,
) -> anyhow::Result<bool> {
    let mut tx = pool.begin().await?;
    projection_settings::lock(&mut tx).await?;
    let current = projection_settings::load_locked(&mut tx).await?;
    let effective = overrides.resolve(current);
    if current.revision != revision
        || !effective.activate
        || effective.generation != Some(generation)
    {
        return Ok(false);
    }
    let existing: Option<i64> = sqlx::query_scalar(
        "SELECT generation FROM forest_release_projection_generation WHERE active",
    )
    .fetch_optional(&mut *tx)
    .await?;
    if existing.is_some_and(|existing| existing >= generation) {
        return Ok(existing == Some(generation));
    }
    if !still_ready(&mut tx, generation, checkpoint).await? {
        return Ok(false);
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
