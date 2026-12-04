//! Releases run as leased, fenced jobs (`forest-release-job`).
//!
//! **Lock order**, everywhere a transaction touches more than one of these:
//! `release_jobs` row → `release_states` row → `terraform_state_locks` row.
//!
//! **Timing.** The holder renews its lease every [`HEARTBEAT_EVERY`]. If no
//! renewal it *sent* has succeeded for [`SELF_FENCE_AFTER`], it interrupts its
//! own terraform (SIGINT), kills it after `INTERRUPT_GRACE` and reports
//! nothing. The watchdog expires a lease only [`EXPIRY_GRACE`] after
//! `leased_until`, which is at least [`LEASE`] after that last successful send,
//! by database time. So the holder is dead before anyone else acts:
//!
//! `SELF_FENCE_AFTER + INTERRUPT_GRACE + KILL_MARGIN < LEASE + EXPIRY_GRACE`
//!
//! (30s + 15s + 5s < 60s + 30s). `holder_dies_before_its_lease_can_expire`
//! fails if one side changes without the other.

use std::{sync::Arc, time::Duration};

use anyhow::Context;
use chrono::{DateTime, Utc};
use mire::{AggregateRoot, EventStore};
use notmad::{Component, ComponentInfo, MadError};
use sqlx::{PgConnection, PgPool};
use tokio::time::Instant;
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

use crate::{
    State,
    destinations::terraform_locks,
    domains::release_job::{
        InterruptReason, JobKind, Outcome, ReleaseJob, ReleaseJobCommand, ReleaseJobEvent, job_id,
    },
    services::release_event_store::{
        EventPayload, InvalidTransition, PostCommit, ReleaseEventStore, ReleaseEventStoreState,
        ReleaseEventType,
    },
};

pub const LEASE: Duration = Duration::from_secs(60);
pub const HEARTBEAT_EVERY: Duration = Duration::from_secs(10);
pub const HEARTBEAT_TIMEOUT: Duration = Duration::from_secs(5);
pub const SELF_FENCE_AFTER: Duration = Duration::from_secs(30);
pub const EXPIRY_GRACE: Duration = Duration::from_secs(30);
pub const KILL_MARGIN: Duration = Duration::from_secs(5);
pub const WATCHDOG_EVERY: Duration = Duration::from_secs(10);
pub const DEFAULT_RUN_CAP: Duration = Duration::from_secs(3 * 60 * 60);

pub const LEASE_EXPIRED: &str = "release interrupted: its forest-server replica stopped renewing \
                                 the release's lease (it was stopped, lost or cut off from the \
                                 database)";

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, clap::ValueEnum)]
pub enum ReleaseJobsMode {
    #[default]
    Off,
    On,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct JobScope {
    pub job_id: String,
    pub fence: i64,
}

#[derive(Debug, thiserror::Error)]
#[error("release job {job_id} no longer holds fence {fence}")]
pub struct JobFenced {
    pub job_id: String,
    pub fence: i64,
}

impl JobScope {
    pub fn principal(&self) -> String {
        terraform_locks::job_principal(&self.job_id, self.fence)
    }

    /// Holds a share lock on the job row until the caller's transaction ends,
    /// so an expiry waits for this write and a write after expiry is refused.
    pub async fn check(&self, conn: &mut PgConnection) -> anyhow::Result<()> {
        let held = sqlx::query_scalar!(
            r#"SELECT 1 AS "held!" FROM release_jobs
               WHERE id = $1 AND fence = $2 AND state = 'claimed'
               FOR SHARE"#,
            self.job_id,
            self.fence,
        )
        .fetch_optional(&mut *conn)
        .await
        .context("check the release job's fence")?;
        match held {
            Some(_) => Ok(()),
            None => Err(JobFenced {
                job_id: self.job_id.clone(),
                fence: self.fence,
            }
            .into()),
        }
    }
}

pub fn is_fenced(e: &anyhow::Error) -> bool {
    e.downcast_ref::<JobFenced>().is_some()
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Completion {
    /// The holder no longer held the lease; nothing was recorded.
    Refused,
    /// The job ended but its release had already ended another way, so
    /// nothing about the release should be announced.
    JobOnly,
    Released,
}

#[derive(Clone)]
pub struct ReleaseJobs {
    db: PgPool,
    events: EventStore,
    releases: ReleaseEventStore,
}

impl ReleaseJobs {
    pub fn new(db: PgPool, events: EventStore, releases: ReleaseEventStore) -> Self {
        Self {
            db,
            events,
            releases,
        }
    }

    /// Claims the release's open offered attempt, else the one after its
    /// highest, else attempt 1, so a server that does not retry still claims
    /// an attempt a retrying one queued. Also moves the release to ASSIGNED
    /// and RUNNING in the same transaction. `None` when the release has left
    /// the queue meanwhile.
    pub async fn offer_and_claim(
        &self,
        release_id: Uuid,
        kind: JobKind,
        owner: &str,
        runner_id: &str,
    ) -> anyhow::Result<Option<JobScope>> {
        let mut scope = self.events.begin_transaction().await?;
        let attempt = sqlx::query_scalar!(
            r#"SELECT COALESCE(
                   (SELECT max(attempt) FROM release_jobs
                    WHERE release_state_id = $1 AND state = 'offered'),
                   (SELECT max(attempt) + 1 FROM release_jobs WHERE release_state_id = $1),
                   1
               ) AS "attempt!""#,
            release_id,
        )
        .fetch_one(&mut **scope.tx())
        .await
        .context("find the release's attempt to claim")?;
        let id = job_id(release_id, attempt);

        let release = sqlx::query!(
            r#"SELECT p.organisation, rs.destination_id, now() AS "now!"
               FROM release_states rs JOIN projects p ON p.id = rs.project_id
               WHERE rs.release_id = $1"#,
            release_id,
        )
        .fetch_optional(&mut **scope.tx())
        .await
        .context("read the release to offer")?
        .context("release not found")?;

        let mut root = scope.load_or_default::<ReleaseJob>(&id).await?;
        let base = root.version;
        root.execute(ReleaseJobCommand::Offer {
            organisation: release.organisation,
            release_state_id: release_id,
            attempt,
            destination_id: release.destination_id,
            kind,
            at: release.now,
        })?;
        let fence = base + root.pending_count() as i64 + 1;
        if let Err(e) = root.execute(ReleaseJobCommand::Claim {
            owner: owner.to_string(),
            fence,
            at: release.now,
        }) {
            scope.rollback().await?;
            tracing::debug!(%release_id, "skipping release (its job is taken): {e}");
            return Ok(None);
        }
        let events = pending(&mut root);
        match scope.save(&mut root).await {
            Ok(()) => {}
            Err(mire::EventStoreError::ConcurrencyConflict { .. }) => {
                tracing::debug!(%release_id, "skipping release (another replica claimed its job)");
                return Ok(None);
            }
            Err(e) => return Err(e.into()),
        }
        project_all(&id, base, &events, &mut *scope.tx()).await?;

        let mut posts = Vec::new();
        for (event, payload) in [
            (
                ReleaseEventType::Assigned,
                EventPayload {
                    runner_id: Some(runner_id.to_string()),
                    ..Default::default()
                },
            ),
            (ReleaseEventType::Started, EventPayload::default()),
        ] {
            match self
                .releases
                .emit_event_in(&mut *scope.tx(), release_id, event, payload, None)
                .await
            {
                Ok(post) => posts.push(post),
                Err(e) if e.downcast_ref::<InvalidTransition>().is_some() => {
                    scope.rollback().await?;
                    tracing::debug!(%release_id, "skipping release (already transitioned): {e}");
                    return Ok(None);
                }
                Err(e) => return Err(e),
            }
        }

        scope.commit().await?;
        for post in posts {
            self.releases.publish(post).await;
        }
        Ok(Some(JobScope { job_id: id, fence }))
    }

    /// Renews the lease. `false` means it is gone: the job ended, the fence
    /// moved on or the lease already ran out. Also keeps the release's
    /// heartbeat columns current for replicas from before jobs.
    pub async fn heartbeat(&self, job: &JobScope) -> anyhow::Result<bool> {
        let renewed = sqlx::query_scalar!(
            r#"WITH job AS (
                   UPDATE release_jobs
                   SET leased_until = now() + make_interval(secs => $3::double precision)
                   WHERE id = $1 AND fence = $2 AND state = 'claimed' AND leased_until >= now()
                   RETURNING release_state_id
               ), release AS (
                   UPDATE release_states SET last_heartbeat_at = now()
                   FROM job
                   WHERE release_states.release_id = job.release_state_id
                     AND release_states.status IN ('ASSIGNED', 'RUNNING')
               )
               SELECT count(*) AS "renewed!" FROM job"#,
            job.job_id,
            job.fence,
            LEASE.as_secs_f64(),
        )
        .fetch_one(&self.db)
        .await
        .context("renew the release job's lease")?;
        Ok(renewed > 0)
    }

    /// Records the outcome and the release's matching transition atomically.
    pub async fn complete(
        &self,
        job: &JobScope,
        outcome: Outcome,
        error: Option<String>,
    ) -> anyhow::Result<Completion> {
        let mut scope = self.events.begin_transaction().await?;
        let row = sqlx::query!(
            r#"SELECT release_state_id, state, fence, now() AS "now!"
               FROM release_jobs WHERE id = $1 FOR UPDATE"#,
            job.job_id,
        )
        .fetch_optional(&mut **scope.tx())
        .await
        .context("lock the release job")?;
        let Some(row) = row.filter(|r| r.state == "claimed" && r.fence == Some(job.fence)) else {
            scope.rollback().await?;
            tracing::warn!(
                job_id = %job.job_id,
                fence = job.fence,
                "refused a release job outcome from a holder that no longer holds the lease"
            );
            return Ok(Completion::Refused);
        };

        let mut root = load(&mut scope, &job.job_id).await?;
        let base = root.version;
        root.execute(ReleaseJobCommand::Complete {
            fence: job.fence,
            outcome,
            error: error.clone(),
            at: row.now,
        })?;
        let events = pending(&mut root);
        scope.save(&mut root).await?;
        project_all(&job.job_id, base, &events, &mut *scope.tx()).await?;

        let (event, payload) = match outcome {
            Outcome::Succeeded => (ReleaseEventType::Succeeded, EventPayload::default()),
            Outcome::Failed => (
                ReleaseEventType::Failed,
                EventPayload {
                    error_message: error,
                    ..Default::default()
                },
            ),
        };
        let post = self
            .transition_in(&mut scope, row.release_state_id, event, payload)
            .await?;
        if outcome == Outcome::Failed {
            release_locks_in(&mut *scope.tx(), job).await?;
        }
        scope.commit().await?;
        Ok(match post {
            Some(post) => {
                self.releases.publish(post).await;
                Completion::Released
            }
            None => Completion::JobOnly,
        })
    }

    /// Committed on its own before terraform starts applying, so it survives
    /// a crash in the middle of the apply.
    pub async fn record_apply_started(&self, job: &JobScope) -> anyhow::Result<()> {
        let mut scope = self.events.begin_transaction().await?;
        job.check(&mut *scope.tx()).await?;
        let now: DateTime<Utc> = sqlx::query_scalar!(r#"SELECT now() AS "now!""#)
            .fetch_one(&mut **scope.tx())
            .await?;
        let mut root = load(&mut scope, &job.job_id).await?;
        let base = root.version;
        root.execute(ReleaseJobCommand::StartApply {
            fence: job.fence,
            at: now,
        })?;
        let events = pending(&mut root);
        scope.save(&mut root).await?;
        project_all(&job.job_id, base, &events, &mut *scope.tx()).await?;
        scope.commit().await?;
        Ok(())
    }

    pub async fn write_plan_output(
        &self,
        job: &JobScope,
        release_id: Uuid,
        output: &str,
    ) -> anyhow::Result<()> {
        let mut tx = self.db.begin().await?;
        job.check(&mut tx).await?;
        sqlx::query!(
            "UPDATE release_states SET plan_output = $2 WHERE release_id = $1",
            release_id,
            output,
        )
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(())
    }

    /// Returns the releases failed. Safe to run on every replica at once.
    pub async fn expire_overdue(&self) -> anyhow::Result<Vec<Uuid>> {
        let overdue = sqlx::query!(
            r#"SELECT id, fence AS "fence!" FROM release_jobs
               WHERE state = 'claimed' AND fence IS NOT NULL
                 AND leased_until < now() - make_interval(secs => $1::double precision)
               ORDER BY leased_until
               LIMIT 100"#,
            EXPIRY_GRACE.as_secs_f64(),
        )
        .fetch_all(&self.db)
        .await
        .context("find release jobs whose lease ran out")?;

        let mut failed = Vec::new();
        for job in overdue {
            let job = JobScope {
                job_id: job.id,
                fence: job.fence,
            };
            match self.expire(&job).await {
                Ok(Some(release_id)) => failed.push(release_id),
                Ok(None) => {}
                Err(e) => {
                    tracing::warn!(job_id = %job.job_id, "could not expire release job: {e:#}")
                }
            }
        }
        Ok(failed)
    }

    /// `None` when the lease was renewed or the job ended meanwhile.
    pub async fn expire(&self, job: &JobScope) -> anyhow::Result<Option<Uuid>> {
        let mut scope = self.events.begin_transaction().await?;
        let row = sqlx::query!(
            r#"UPDATE release_jobs SET state = 'interrupted', updated_at = clock_timestamp()
               WHERE id = $1 AND fence = $2 AND state = 'claimed'
                 AND leased_until < now() - make_interval(secs => $3::double precision)
               RETURNING release_state_id, now() AS "now!""#,
            job.job_id,
            job.fence,
            EXPIRY_GRACE.as_secs_f64(),
        )
        .fetch_optional(&mut **scope.tx())
        .await
        .context("interrupt the release job")?;
        let Some(row) = row else {
            scope.rollback().await?;
            return Ok(None);
        };

        let mut root = load(&mut scope, &job.job_id).await?;
        let base = root.version;
        root.execute(ReleaseJobCommand::Expire {
            fence: job.fence,
            reason: InterruptReason::LeaseExpired,
            at: row.now,
        })?;
        let events = pending(&mut root);
        scope.save(&mut root).await?;
        project_all(&job.job_id, base, &events, &mut *scope.tx()).await?;

        let post = self
            .transition_in(
                &mut scope,
                row.release_state_id,
                ReleaseEventType::Failed,
                EventPayload {
                    error_message: Some(LEASE_EXPIRED.into()),
                    ..Default::default()
                },
            )
            .await?;
        let released = release_locks_in(&mut *scope.tx(), job).await?;
        scope.commit().await?;

        tracing::warn!(
            job_id = %job.job_id,
            fence = job.fence,
            release_id = %row.release_state_id,
            released_locks = released,
            "release job lease expired: interrupted the job and failed its release"
        );
        let failed = post.is_some();
        if let Some(post) = post {
            self.releases.publish(post).await;
        }
        Ok(failed.then_some(row.release_state_id))
    }

    async fn transition_in(
        &self,
        scope: &mut mire::TransactionScope<'_>,
        release_id: Uuid,
        event: ReleaseEventType,
        payload: EventPayload,
    ) -> anyhow::Result<Option<PostCommit>> {
        match self
            .releases
            .emit_event_in(&mut *scope.tx(), release_id, event, payload, None)
            .await
        {
            Ok(post) => Ok(Some(post)),
            Err(e) if e.downcast_ref::<InvalidTransition>().is_some() => {
                tracing::warn!(%release_id, "release job ended on a release that already ended: {e}");
                Ok(None)
            }
            Err(e) => Err(e),
        }
    }
}

async fn load(
    scope: &mut mire::TransactionScope<'_>,
    id: &str,
) -> anyhow::Result<AggregateRoot<ReleaseJob>> {
    scope
        .load::<ReleaseJob>(id)
        .await?
        .with_context(|| format!("release job {id} has no stream"))
}

fn pending(root: &mut AggregateRoot<ReleaseJob>) -> Vec<ReleaseJobEvent> {
    let events = root.take_pending();
    root.restore_pending(events.clone());
    events
}

async fn release_locks_in(conn: &mut PgConnection, job: &JobScope) -> anyhow::Result<u64> {
    Ok(sqlx::query!(
        "DELETE FROM terraform_state_locks WHERE principal = $1",
        job.principal(),
    )
    .execute(&mut *conn)
    .await
    .context("release the terraform state locks of the release job")?
    .rows_affected())
}

async fn project_all(
    id: &str,
    base: i64,
    events: &[ReleaseJobEvent],
    conn: &mut PgConnection,
) -> anyhow::Result<()> {
    for (offset, event) in events.iter().enumerate() {
        apply_release_job(id, base + 1 + offset as i64, event, conn).await?;
    }
    Ok(())
}

/// The single definition of what a release-job event means for
/// `release_jobs`. Every write is guarded by `stream_version`, and heartbeats
/// never touch it, so a replayed claim cannot pull `leased_until` back.
pub async fn apply_release_job(
    id: &str,
    stream_version: i64,
    event: &ReleaseJobEvent,
    conn: &mut PgConnection,
) -> anyhow::Result<()> {
    let state = match event {
        ReleaseJobEvent::Offered {
            organisation,
            release_state_id,
            attempt,
            destination_id,
            kind,
            ..
        } => {
            sqlx::query!(
                r#"INSERT INTO release_jobs
                       (id, organisation, release_state_id, attempt, destination_id, kind,
                        state, stream_version)
                   VALUES ($1, $2, $3, $4, $5, $6, 'offered', $7)
                   ON CONFLICT (id) DO NOTHING"#,
                id,
                organisation,
                release_state_id,
                attempt,
                destination_id,
                kind.as_str(),
                stream_version,
            )
            .execute(&mut *conn)
            .await
            .context("project offered release job")?;
            return Ok(());
        }
        ReleaseJobEvent::Claimed { owner, fence, at } => {
            sqlx::query!(
                r#"UPDATE release_jobs SET
                       state = 'claimed', owner = $3, fence = $4,
                       leased_until = GREATEST(
                           COALESCE(leased_until, '-infinity'),
                           $5::timestamptz + make_interval(secs => $6::double precision)
                       ),
                       stream_version = $2, updated_at = clock_timestamp()
                   WHERE id = $1 AND stream_version < $2"#,
                id,
                stream_version,
                owner,
                fence,
                at,
                LEASE.as_secs_f64(),
            )
            .execute(&mut *conn)
            .await
            .context("project claimed release job")?;
            return Ok(());
        }
        ReleaseJobEvent::ApplyStarted { at, .. } => {
            sqlx::query!(
                r#"UPDATE release_jobs SET
                       apply_started_at = $3, stream_version = $2, updated_at = clock_timestamp()
                   WHERE id = $1 AND stream_version < $2"#,
                id,
                stream_version,
                at,
            )
            .execute(&mut *conn)
            .await
            .context("project release job apply start")?;
            return Ok(());
        }
        ReleaseJobEvent::Released { .. } => {
            sqlx::query!(
                r#"UPDATE release_jobs SET
                       state = 'offered', owner = NULL, leased_until = NULL,
                       stream_version = $2, updated_at = clock_timestamp()
                   WHERE id = $1 AND stream_version < $2"#,
                id,
                stream_version,
            )
            .execute(&mut *conn)
            .await
            .context("project released release job")?;
            return Ok(());
        }
        ReleaseJobEvent::Succeeded { .. } => "succeeded",
        ReleaseJobEvent::Failed { .. } => "failed",
        ReleaseJobEvent::Interrupted { .. } => "interrupted",
    };
    sqlx::query!(
        r#"UPDATE release_jobs SET
               state = $3, stream_version = $2, updated_at = clock_timestamp()
           WHERE id = $1 AND stream_version < $2"#,
        id,
        stream_version,
        state,
    )
    .execute(&mut *conn)
    .await
    .context("project ended release job")?;
    Ok(())
}

#[derive(Clone)]
pub struct CurrentJob {
    pub job: JobScope,
    pub jobs: ReleaseJobs,
}

tokio::task_local! {
    static CURRENT: CurrentJob;
}

pub async fn with_job<F: std::future::Future>(current: Option<CurrentJob>, work: F) -> F::Output {
    match current {
        Some(current) => CURRENT.scope(current, work).await,
        None => work.await,
    }
}

pub fn current() -> Option<CurrentJob> {
    CURRENT.try_with(CurrentJob::clone).ok()
}

/// Records that the current job is about to apply. A no-op outside a job;
/// an error (abort the apply) once the job no longer holds its lease.
pub async fn apply_starting() -> anyhow::Result<()> {
    match current() {
        Some(current) => current.jobs.record_apply_started(&current.job).await,
        None => Ok(()),
    }
}

/// Keeps a claimed job's lease alive and says when the holder must stop.
/// `lost` fires when a renewal finds the lease gone, or when no renewal sent
/// in the last [`SELF_FENCE_AFTER`] has succeeded. Dropping it stops both
/// tasks.
pub struct LeaseKeeper {
    pub lost: CancellationToken,
    stop: CancellationToken,
}

impl Drop for LeaseKeeper {
    fn drop(&mut self) {
        self.stop.cancel();
    }
}

impl LeaseKeeper {
    /// `claim_sent` is when the claim's transaction was opened: the lease it
    /// set runs from no earlier than that.
    pub fn start(jobs: ReleaseJobs, job: JobScope, claim_sent: Instant) -> Self {
        Self::start_with(
            move |job| {
                let jobs = jobs.clone();
                async move { jobs.heartbeat(&job).await }
            },
            job,
            claim_sent,
        )
    }

    pub fn start_with<F, Fut>(renew: F, job: JobScope, claim_sent: Instant) -> Self
    where
        F: Fn(JobScope) -> Fut + Send + 'static,
        Fut: std::future::Future<Output = anyhow::Result<bool>> + Send,
    {
        let lost = CancellationToken::new();
        let stop = CancellationToken::new();
        let last_ok = Arc::new(std::sync::Mutex::new(claim_sent));

        tokio::spawn({
            let (lost, stop, last_ok, job) =
                (lost.clone(), stop.clone(), last_ok.clone(), job.clone());
            async move {
                let mut interval =
                    tokio::time::interval_at(Instant::now() + HEARTBEAT_EVERY, HEARTBEAT_EVERY);
                interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
                loop {
                    tokio::select! {
                        _ = stop.cancelled() => break,
                        _ = lost.cancelled() => break,
                        _ = interval.tick() => {}
                    }
                    let sent = Instant::now();
                    match tokio::time::timeout(HEARTBEAT_TIMEOUT, renew(job.clone())).await {
                        Ok(Ok(true)) => {
                            let mut last = last_ok.lock().expect("lease clock");
                            *last = (*last).max(sent);
                        }
                        Ok(Ok(false)) => {
                            tracing::warn!(job_id = %job.job_id, fence = job.fence, "release job lease lost: stopping its run");
                            lost.cancel();
                        }
                        Ok(Err(e)) => {
                            tracing::warn!(job_id = %job.job_id, "could not renew the release job's lease: {e:#}")
                        }
                        Err(_) => {
                            tracing::warn!(job_id = %job.job_id, "renewing the release job's lease timed out")
                        }
                    }
                }
            }
        });

        tokio::spawn({
            let (lost, stop) = (lost.clone(), stop.clone());
            async move {
                loop {
                    let deadline = *last_ok.lock().expect("lease clock") + SELF_FENCE_AFTER;
                    if Instant::now() >= deadline {
                        tracing::warn!(
                            job_id = %job.job_id,
                            fence = job.fence,
                            "no lease renewal succeeded for {}s: fencing this release job's run",
                            SELF_FENCE_AFTER.as_secs()
                        );
                        lost.cancel();
                        break;
                    }
                    tokio::select! {
                        _ = stop.cancelled() => break,
                        _ = lost.cancelled() => break,
                        _ = tokio::time::sleep_until(deadline) => {}
                    }
                }
            }
        });

        Self { lost, stop }
    }
}

pub struct ReleaseJobWatchdog {
    jobs: ReleaseJobs,
    state: State,
}

impl ReleaseJobWatchdog {
    pub fn new(state: &State) -> Self {
        Self {
            jobs: state.release_jobs(),
            state: state.clone(),
        }
    }
}

impl Component for ReleaseJobWatchdog {
    fn info(&self) -> ComponentInfo {
        "forest-server/release-job-watchdog".into()
    }

    async fn run(&self, cancellation_token: CancellationToken) -> Result<(), MadError> {
        let mut interval = tokio::time::interval(WATCHDOG_EVERY);
        interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        loop {
            tokio::select! {
                _ = cancellation_token.cancelled() => break,
                _ = interval.tick() => {}
            }
            match self.jobs.expire_overdue().await {
                Ok(failed) => {
                    for release_id in failed {
                        crate::release_reaper::notify_failed(
                            &self.state,
                            release_id,
                            LEASE_EXPIRED,
                        )
                        .await;
                    }
                }
                Err(e) => tracing::error!("release job watchdog error: {e:#}"),
            }
        }
        Ok(())
    }
}

pub trait ReleaseJobsState {
    fn release_jobs(&self) -> ReleaseJobs;
}

impl ReleaseJobsState for State {
    fn release_jobs(&self) -> ReleaseJobs {
        ReleaseJobs::new(
            self.db.clone(),
            self.event_store.clone(),
            self.release_event_store(),
        )
    }
}

#[cfg(test)]
#[path = "release_jobs_tests.rs"]
mod tests;
