//! Releases run as leased, fenced jobs (`forest-release-job`).
//!
//! **Lock order**, everywhere a transaction touches more than one of these:
//! `release_jobs` row → target advisory lock → `release_states` row →
//! `terraform_state_locks` row → `terraform_plans` rows. A claim starts at
//! the target lock: the job row it then writes is offered, so no requeue
//! holds it.
//!
//! **A claim commits only together with its release's QUEUED → ASSIGNED.**
//! That transition is refused for a release that is not `QUEUED`, and the
//! refusal rolls the whole claim back, so an offered job left on a release
//! that ended another way can never be claimed. The watchdog withdraws such
//! jobs ([`ReleaseJobs::withdraw_stale`]), but only as cleanup.
//!
//! **Outside a transaction, an offered job exists only on a `QUEUED`
//! release.** The sweep relies on it: anything that offers a job, or moves a
//! release with an offered job out of `QUEUED` and back, must do both in one
//! transaction, or the sweep withdraws the job in between.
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
        InterruptReason, Interruption, JobKind, Outcome, ReleaseJob, ReleaseJobCommand,
        ReleaseJobEvent, RetryDecision, TofuExit, decide_retry, job_id, parse_job_id,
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

impl JobScope {
    /// [`Self::check`], and also refused once the lease ran out, before the
    /// watchdog has expired it.
    pub async fn check_leased(&self, conn: &mut PgConnection) -> anyhow::Result<()> {
        let held = sqlx::query_scalar!(
            r#"SELECT 1 AS "held!" FROM release_jobs
               WHERE id = $1 AND fence = $2 AND state = 'claimed' AND leased_until >= now()
               FOR SHARE"#,
            self.job_id,
            self.fence,
        )
        .fetch_optional(&mut *conn)
        .await
        .context("check the release job's lease")?;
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

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AfterInterrupt {
    /// The release had already ended another way (a cancel won); only the job
    /// ended.
    JobOnly,
    Requeued {
        attempt: i32,
    },
    Failed {
        error: String,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Expired {
    pub release_id: Uuid,
    pub after: AfterInterrupt,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WithdrawnJob {
    pub job_id: String,
    pub release_id: Uuid,
    pub release_status: String,
}

#[derive(Clone)]
pub struct ReleaseJobs {
    db: PgPool,
    events: EventStore,
    releases: ReleaseEventStore,
    retries: bool,
}

impl ReleaseJobs {
    pub fn new(db: PgPool, events: EventStore, releases: ReleaseEventStore) -> Self {
        Self {
            db,
            events,
            releases,
            retries: false,
        }
    }

    /// With retries an interrupted job may requeue its release for another
    /// attempt (`FOREST_RELEASE_JOBS=on`). Intake always fails on interruption.
    pub fn with_retries(mut self, retries: bool) -> Self {
        self.retries = retries;
        self
    }

    pub fn retries(&self) -> bool {
        self.retries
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
        lock_target(&mut *scope.tx(), release_id).await?;
        let retrying = open_retry_in(&mut *scope.tx(), release_id).await?.is_some();
        if !retrying && retry_holds_target_in(&mut *scope.tx(), release_id).await? {
            scope.rollback().await?;
            tracing::debug!(%release_id, "skipping release (a retry for its target goes first)");
            return Ok(None);
        }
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
        crate::persistence::repositories::release_intent_display_capture::capture(
            &mut scope,
            &[posts[0].release_intent_id],
        )
        .await?;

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
            discard_plan_in(&mut *scope.tx(), row.release_state_id).await?;
        }
        capture_transition(&mut scope, post.as_ref()).await?;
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

    /// Safe to run on every replica at once.
    pub async fn expire_overdue(&self) -> anyhow::Result<Vec<Expired>> {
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

        let mut expired = Vec::new();
        for job in overdue {
            let job = JobScope {
                job_id: job.id,
                fence: job.fence,
            };
            match self.expire(&job).await {
                Ok(Some(e)) => expired.push(e),
                Ok(None) => {}
                Err(e) => {
                    tracing::warn!(job_id = %job.job_id, "could not expire release job: {e:#}")
                }
            }
        }
        Ok(expired)
    }

    /// `None` when the lease was renewed or the job ended meanwhile.
    pub async fn expire(&self, job: &JobScope) -> anyhow::Result<Option<Expired>> {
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

        let command = ReleaseJobCommand::Expire {
            fence: job.fence,
            reason: InterruptReason::LeaseExpired,
            at: row.now,
        };
        let (after, post) = self
            .interrupted_in(
                &mut scope,
                job,
                row.release_state_id,
                command,
                InterruptReason::LeaseExpired,
                TofuExit::Unknown,
            )
            .await?;
        capture_transition(&mut scope, post.as_ref()).await?;
        scope.commit().await?;

        tracing::warn!(
            job_id = %job.job_id,
            fence = job.fence,
            release_id = %row.release_state_id,
            ?after,
            "release job lease expired: interrupted the job"
        );
        if let Some(post) = post {
            self.releases.publish(post).await;
        }
        Ok(Some(Expired {
            release_id: row.release_state_id,
            after,
        }))
    }

    pub async fn stale_offered_count(&self) -> anyhow::Result<i64> {
        Ok(sqlx::query_scalar!(
            r#"SELECT count(*) AS "stale!" FROM release_jobs j
               JOIN release_states rs ON rs.release_id = j.release_state_id
               WHERE j.state = 'offered' AND rs.status <> 'QUEUED'"#,
        )
        .fetch_one(&self.db)
        .await
        .context("count offered release jobs whose release left the queue")?)
    }

    /// Safe on every replica at once: a job claimed or withdrawn meanwhile is
    /// skipped until the next tick.
    pub async fn withdraw_stale(&self) -> anyhow::Result<Vec<WithdrawnJob>> {
        let stale = sqlx::query_scalar!(
            r#"SELECT j.id FROM release_jobs j
               JOIN release_states rs ON rs.release_id = j.release_state_id
               WHERE j.state = 'offered' AND rs.status <> 'QUEUED'
               ORDER BY j.created_at
               LIMIT 100"#,
        )
        .fetch_all(&self.db)
        .await
        .context("find offered release jobs whose release left the queue")?;

        let mut withdrawn = Vec::new();
        for id in stale {
            match self.withdraw(&id).await {
                Ok(Some(job)) => {
                    tracing::info!(
                        job_id = %job.job_id,
                        release_id = %job.release_id,
                        release_status = %job.release_status,
                        "withdrew an offered release job whose release left the queue"
                    );
                    withdrawn.push(job);
                }
                Ok(None) => {}
                Err(e) => tracing::warn!(job_id = %id, "could not withdraw release job: {e:#}"),
            }
        }
        Ok(withdrawn)
    }

    /// The release's status is read without a lock. A release that is not
    /// `QUEUED` returns to the queue only through a requeue, which claims
    /// nothing and offers a new attempt in its own transaction, so the job
    /// read here stays unclaimable. `Release` would break that by moving a
    /// claimed job back to offered on a running release: whatever starts
    /// calling it must requeue the release in the same transaction.
    async fn withdraw(&self, id: &str) -> anyhow::Result<Option<WithdrawnJob>> {
        let mut scope = self.events.begin_transaction().await?;
        let Some(mut root) = scope.load::<ReleaseJob>(id).await? else {
            scope.rollback().await?;
            return Ok(None);
        };
        let release = sqlx::query!(
            r#"SELECT rs.release_id, rs.status, now() AS "now!"
               FROM release_jobs j JOIN release_states rs ON rs.release_id = j.release_state_id
               WHERE j.id = $1"#,
            id,
        )
        .fetch_optional(&mut **scope.tx())
        .await
        .context("read the release of an offered job")?;
        let Some(release) = release.filter(|r| r.status != "QUEUED") else {
            scope.rollback().await?;
            return Ok(None);
        };

        let base = root.version;
        root.execute(ReleaseJobCommand::Withdraw {
            release_status: release.status.clone(),
            at: release.now,
        })?;
        let events = pending(&mut root);
        if events.is_empty() {
            scope.rollback().await?;
            return Ok(None);
        }
        match scope.save(&mut root).await {
            Ok(()) => {}
            Err(mire::EventStoreError::ConcurrencyConflict { .. }) => return Ok(None),
            Err(e) => return Err(e.into()),
        }
        project_all(id, base, &events, &mut *scope.tx()).await?;
        scope.commit().await?;
        Ok(Some(WithdrawnJob {
            job_id: id.to_string(),
            release_id: release.release_id,
            release_status: release.status,
        }))
    }

    /// The holder reports that its step was stopped before it ended (its
    /// replica's drain ran out). Refused, like a completion, once the holder
    /// no longer holds the lease.
    pub async fn interrupt(
        &self,
        job: &JobScope,
        reason: InterruptReason,
        tofu_exit: TofuExit,
    ) -> anyhow::Result<Option<AfterInterrupt>> {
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
                "refused a release job interruption from a holder that no longer holds the lease"
            );
            return Ok(None);
        };

        let command = ReleaseJobCommand::Interrupt {
            fence: job.fence,
            reason,
            tofu_exit,
            at: row.now,
        };
        let (after, post) = self
            .interrupted_in(
                &mut scope,
                job,
                row.release_state_id,
                command,
                reason,
                tofu_exit,
            )
            .await?;
        capture_transition(&mut scope, post.as_ref()).await?;
        scope.commit().await?;
        if let Some(post) = post {
            self.releases.publish(post).await;
        }
        Ok(Some(after))
    }

    /// Records the job's `Interrupted` and, in the same transaction, either
    /// requeues the release with the next attempt offered or fails it. The
    /// caller holds the job row; this takes the release row, then compare-
    /// deletes the dead fence's terraform locks, so the next attempt never
    /// meets them.
    async fn interrupted_in(
        &self,
        scope: &mut mire::TransactionScope<'_>,
        job: &JobScope,
        release_id: Uuid,
        command: ReleaseJobCommand,
        reason: InterruptReason,
        tofu_exit: TofuExit,
    ) -> anyhow::Result<(AfterInterrupt, Option<PostCommit>)> {
        let mut root = load(scope, &job.job_id).await?;
        let base = root.version;
        root.execute(command)?;
        let events = pending(&mut root);
        scope.save(&mut root).await?;
        project_all(&job.job_id, base, &events, &mut *scope.tx()).await?;
        lock_target(&mut *scope.tx(), release_id).await?;

        let decision = if self.retries {
            let attempt = sqlx::query!(
                r#"SELECT j.kind, j.attempt, j.organisation, j.destination_id,
                          j.apply_started_at IS NOT NULL AS "apply_started!",
                          EXISTS (
                              SELECT 1 FROM release_jobs prior
                              WHERE prior.release_state_id = j.release_state_id
                                AND prior.attempt < j.attempt
                                AND prior.apply_started_at IS NOT NULL
                          ) AS "prior_apply_started!"
                   FROM release_jobs j WHERE j.id = $1"#,
                job.job_id,
            )
            .fetch_one(&mut **scope.tx())
            .await
            .context("read the interrupted attempt")?;
            let kind = match attempt.kind.as_str() {
                "plan" => JobKind::Plan,
                _ => JobKind::Apply,
            };
            let interruption = Interruption {
                kind,
                attempt: attempt.attempt,
                reason,
                tofu_exit,
                apply_started: attempt.apply_started,
                prior_apply_started: attempt.prior_apply_started,
            };
            Some((
                decide_retry(&interruption),
                interruption,
                attempt.organisation,
                attempt.destination_id,
            ))
        } else {
            None
        };

        let (after, post) = match decision {
            Some((RetryDecision::Retry { attempt, mode }, interruption, organisation, dest)) => {
                let payload = EventPayload {
                    reason: Some(format!(
                        "attempt {} interrupted: {}; attempt {attempt} {}",
                        interruption.attempt,
                        interruption.describe(),
                        mode.describe()
                    )),
                    ..Default::default()
                };
                let post = self
                    .transition_in(scope, release_id, ReleaseEventType::Requeued, payload)
                    .await?;
                end_dead_attempt_in(&mut *scope.tx(), job).await?;
                match post {
                    Some(post) => {
                        self.offer_in(
                            scope,
                            release_id,
                            attempt,
                            organisation,
                            dest,
                            interruption.kind,
                        )
                        .await?;
                        (AfterInterrupt::Requeued { attempt }, Some(post))
                    }
                    None => (AfterInterrupt::JobOnly, None),
                }
            }
            Some((RetryDecision::GiveUp { message }, ..)) => {
                self.fail_in(scope, job, release_id, message).await?
            }
            None => {
                let message = match reason {
                    InterruptReason::LeaseExpired => LEASE_EXPIRED.to_string(),
                    InterruptReason::Drained => {
                        format!(
                            "{}: {}",
                            crate::release_drain::INTERRUPTED,
                            reason.describe()
                        )
                    }
                };
                self.fail_in(scope, job, release_id, message).await?
            }
        };
        Ok((after, post))
    }

    async fn fail_in(
        &self,
        scope: &mut mire::TransactionScope<'_>,
        job: &JobScope,
        release_id: Uuid,
        error: String,
    ) -> anyhow::Result<(AfterInterrupt, Option<PostCommit>)> {
        let post = self
            .transition_in(
                scope,
                release_id,
                ReleaseEventType::Failed,
                EventPayload {
                    error_message: Some(error.clone()),
                    ..Default::default()
                },
            )
            .await?;
        end_dead_attempt_in(&mut *scope.tx(), job).await?;
        discard_plan_in(&mut *scope.tx(), release_id).await?;
        Ok(match post {
            Some(post) => (AfterInterrupt::Failed { error }, Some(post)),
            None => (AfterInterrupt::JobOnly, None),
        })
    }

    async fn offer_in(
        &self,
        scope: &mut mire::TransactionScope<'_>,
        release_id: Uuid,
        attempt: i32,
        organisation: String,
        destination_id: Uuid,
        kind: JobKind,
    ) -> anyhow::Result<()> {
        let id = job_id(release_id, attempt);
        let now: DateTime<Utc> = sqlx::query_scalar!(r#"SELECT now() AS "now!""#)
            .fetch_one(&mut **scope.tx())
            .await?;
        let mut root = scope.load_or_default::<ReleaseJob>(&id).await?;
        let base = root.version;
        root.execute(ReleaseJobCommand::Offer {
            organisation,
            release_state_id: release_id,
            attempt,
            destination_id,
            kind,
            at: now,
        })?;
        let events = pending(&mut root);
        scope.save(&mut root).await?;
        project_all(&id, base, &events, &mut *scope.tx()).await?;
        Ok(())
    }

    pub async fn apply_started(&self, job: &JobScope) -> anyhow::Result<bool> {
        Ok(sqlx::query_scalar!(
            r#"SELECT apply_started_at IS NOT NULL AS "started!" FROM release_jobs WHERE id = $1"#,
            job.job_id,
        )
        .fetch_one(&self.db)
        .await
        .context("check whether the release job started applying")?)
    }

    /// An earlier attempt of this job's release recorded `ApplyStarted`, so
    /// this attempt must not apply again: it re-plans to see what landed.
    pub async fn prior_apply_started(&self, job: &JobScope) -> anyhow::Result<bool> {
        let (release_id, attempt) =
            parse_job_id(&job.job_id).context("a release job id is {release}/{attempt}")?;
        let started = sqlx::query_scalar!(
            r#"SELECT EXISTS (
                   SELECT 1 FROM release_jobs
                   WHERE release_state_id = $1 AND attempt < $2
                     AND apply_started_at IS NOT NULL
               ) AS "started!""#,
            release_id,
            attempt,
        )
        .fetch_one(&self.db)
        .await
        .context("check earlier attempts for an apply start")?;
        Ok(started)
    }

    /// The attempt the release's open job is offered at, if a requeue left
    /// one: a retry, which was admitted already.
    pub async fn retry_attempt(&self, release_id: Uuid) -> anyhow::Result<Option<i32>> {
        let mut conn = self.db.acquire().await?;
        open_retry_in(&mut conn, release_id).await
    }

    /// Another release for the same target is queued for a retry, and goes
    /// first: it had already started there. The claim checks it again under
    /// the target lock.
    pub async fn retry_holds_target(&self, release_id: Uuid) -> anyhow::Result<bool> {
        let mut conn = self.db.acquire().await?;
        retry_holds_target_in(&mut conn, release_id).await
    }

    /// With `running`, also stops a started release: its claimed job ends, so
    /// the holder's lease renewal fails. `false` when nothing was cancelled.
    pub async fn cancel(
        &self,
        release_id: Uuid,
        reason: &str,
        running: bool,
    ) -> anyhow::Result<bool> {
        let mut scope = self.events.begin_transaction().await?;
        let claimed_job = "SELECT id, fence FROM release_jobs
             WHERE release_state_id = $1 AND state = 'claimed' AND fence IS NOT NULL
             ORDER BY attempt DESC LIMIT 1
             FOR UPDATE";
        let mut claimed: Option<(String, i64)> = sqlx::query_as(claimed_job)
            .bind(release_id)
            .fetch_optional(&mut **scope.tx())
            .await
            .context("lock the release's claimed job")?;
        let status: Option<String> = sqlx::query_scalar(
            "SELECT status FROM release_states WHERE release_id = $1 FOR UPDATE",
        )
        .bind(release_id)
        .fetch_optional(&mut **scope.tx())
        .await
        .context("lock the release")?;
        let cancellable = match status.as_deref() {
            Some("QUEUED") => true,
            Some("ASSIGNED" | "RUNNING") => running,
            _ => false,
        };
        if !cancellable {
            scope.rollback().await?;
            return Ok(false);
        }
        if claimed.is_none() && status.as_deref() != Some("QUEUED") {
            claimed = sqlx::query_as(claimed_job)
                .bind(release_id)
                .fetch_optional(&mut **scope.tx())
                .await
                .context("lock the release's claimed job")?;
        }
        if let Some((job_id, fence)) = claimed {
            let job = JobScope { job_id, fence };
            let now: DateTime<Utc> = sqlx::query_scalar("SELECT now()")
                .fetch_one(&mut **scope.tx())
                .await?;
            let mut root = load(&mut scope, &job.job_id).await?;
            let base = root.version;
            root.execute(ReleaseJobCommand::Complete {
                fence: job.fence,
                outcome: Outcome::Failed,
                error: Some(reason.to_string()),
                at: now,
            })?;
            let events = pending(&mut root);
            scope.save(&mut root).await?;
            project_all(&job.job_id, base, &events, &mut *scope.tx()).await?;
            release_locks_in(&mut *scope.tx(), &job).await?;
        }
        let post = self
            .transition_in(
                &mut scope,
                release_id,
                ReleaseEventType::Cancelled,
                EventPayload {
                    error_message: Some(reason.to_string()),
                    ..Default::default()
                },
            )
            .await?;
        let Some(post) = post else {
            scope.rollback().await?;
            return Ok(false);
        };
        discard_plan_in(&mut *scope.tx(), release_id).await?;
        capture_transition(&mut scope, Some(&post)).await?;
        scope.commit().await?;
        self.releases.publish(post).await;
        Ok(true)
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

async fn capture_transition(
    scope: &mut mire::TransactionScope<'_>,
    post: Option<&PostCommit>,
) -> anyhow::Result<()> {
    if let Some(post) = post {
        crate::persistence::repositories::release_intent_display_capture::capture(
            scope,
            &[post.release_intent_id],
        )
        .await?;
    }
    Ok(())
}

/// Serialises requeues and claims of one target (project and destination),
/// so a newer release cannot claim it between a retry's requeue and the
/// check that would have held it back.
async fn lock_target(conn: &mut PgConnection, release_id: Uuid) -> anyhow::Result<()> {
    sqlx::query!(
        r#"SELECT FROM release_states rs,
               pg_advisory_xact_lock(hashtextextended(
                   rs.project_id::text || '/' || rs.destination_id::text, 0))
           WHERE rs.release_id = $1"#,
        release_id,
    )
    .execute(&mut *conn)
    .await
    .context("lock the release's target")?;
    Ok(())
}

async fn open_retry_in(conn: &mut PgConnection, release_id: Uuid) -> anyhow::Result<Option<i32>> {
    Ok(sqlx::query_scalar!(
        r#"SELECT max(attempt) FROM release_jobs
           WHERE release_state_id = $1 AND state = 'offered' AND attempt > 1"#,
        release_id,
    )
    .fetch_one(&mut *conn)
    .await
    .context("look up the release's retry")?)
}

async fn retry_holds_target_in(conn: &mut PgConnection, release_id: Uuid) -> anyhow::Result<bool> {
    sqlx::query_scalar::<_, bool>(
        "SELECT EXISTS (
             SELECT 1 FROM release_states rs
             JOIN release_states retry
               ON retry.project_id = rs.project_id
              AND retry.destination_id = rs.destination_id
              AND retry.release_id <> rs.release_id
              AND retry.status = 'QUEUED'
             JOIN release_jobs j ON j.release_state_id = retry.release_id
             WHERE rs.release_id = $1 AND j.state = 'offered' AND j.attempt > 1
               AND NOT rs.preview AND NOT retry.preview
         )",
    )
    .bind(release_id)
    .fetch_one(&mut *conn)
    .await
    .context("look for a retry holding the release's target")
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

/// The dead fence's terraform locks go, so the next attempt never meets
/// them. So does the release's saved plan once this attempt started applying:
/// whatever runs the release next without step 3's re-plan (the flag off, an
/// older server) then refuses instead of applying it a second time.
async fn end_dead_attempt_in(conn: &mut PgConnection, job: &JobScope) -> anyhow::Result<()> {
    release_locks_in(&mut *conn, job).await?;
    sqlx::query!(
        "DELETE FROM terraform_plans tp
         USING release_jobs j, release_states rs
         WHERE j.id = $1 AND j.apply_started_at IS NOT NULL
           AND rs.release_id = j.release_state_id
           AND tp.release_intent_id = rs.release_intent_id
           AND tp.destination_id = rs.destination_id",
        job.job_id,
    )
    .execute(&mut *conn)
    .await
    .context("discard the saved plan of an apply that had started")?;
    Ok(())
}

/// A release that ends failed never applies its saved plan, which can hold
/// every secret its state does, so it goes now rather than at the prune.
async fn discard_plan_in(conn: &mut PgConnection, release_id: Uuid) -> anyhow::Result<()> {
    sqlx::query!(
        "DELETE FROM terraform_plans tp
         USING release_states rs
         WHERE rs.release_id = $1
           AND tp.release_intent_id = rs.release_intent_id
           AND tp.destination_id = rs.destination_id",
        release_id,
    )
    .execute(&mut *conn)
    .await
    .context("discard the saved plan of a failed release")?;
    Ok(())
}

async fn release_locks_in(conn: &mut PgConnection, job: &JobScope) -> anyhow::Result<u64> {
    Ok(
        sqlx::query("DELETE FROM terraform_state_locks WHERE principal = $1")
            .bind(job.principal())
            .execute(&mut *conn)
            .await
            .context("release the terraform state locks of the release job")?
            .rows_affected(),
    )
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
        ReleaseJobEvent::Withdrawn { .. } => "withdrawn",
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

#[derive(Clone, Copy)]
pub(crate) struct LeaseKeeperTiming {
    pub(crate) heartbeat_every: Duration,
    pub(crate) heartbeat_timeout: Duration,
    pub(crate) self_fence_after: Duration,
}

impl Default for LeaseKeeperTiming {
    fn default() -> Self {
        Self {
            heartbeat_every: HEARTBEAT_EVERY,
            heartbeat_timeout: HEARTBEAT_TIMEOUT,
            self_fence_after: SELF_FENCE_AFTER,
        }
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
    pub(crate) fn start(
        jobs: ReleaseJobs,
        job: JobScope,
        claim_sent: Instant,
        timing: LeaseKeeperTiming,
    ) -> Self {
        Self::start_with_timing(
            move |job| {
                let jobs = jobs.clone();
                async move { jobs.heartbeat(&job).await }
            },
            job,
            claim_sent,
            timing,
        )
    }

    #[cfg(test)]
    pub(crate) fn start_with<F, Fut>(renew: F, job: JobScope, claim_sent: Instant) -> Self
    where
        F: Fn(JobScope) -> Fut + Send + 'static,
        Fut: Future<Output = anyhow::Result<bool>> + Send,
    {
        Self::start_with_timing(renew, job, claim_sent, LeaseKeeperTiming::default())
    }

    fn start_with_timing<F, Fut>(
        renew: F,
        job: JobScope,
        claim_sent: Instant,
        timing: LeaseKeeperTiming,
    ) -> Self
    where
        F: Fn(JobScope) -> Fut + Send + 'static,
        Fut: Future<Output = anyhow::Result<bool>> + Send,
    {
        let lost = CancellationToken::new();
        let stop = CancellationToken::new();
        let last_ok = Arc::new(std::sync::Mutex::new(claim_sent));

        tokio::spawn({
            let (lost, stop, last_ok, job) =
                (lost.clone(), stop.clone(), last_ok.clone(), job.clone());
            async move {
                let mut interval = tokio::time::interval_at(
                    Instant::now() + timing.heartbeat_every,
                    timing.heartbeat_every,
                );
                interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
                loop {
                    tokio::select! {
                        _ = stop.cancelled() => break,
                        _ = lost.cancelled() => break,
                        _ = interval.tick() => {}
                    }
                    let sent = Instant::now();
                    match tokio::time::timeout(timing.heartbeat_timeout, renew(job.clone())).await {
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
                    let deadline = *last_ok.lock().expect("lease clock") + timing.self_fence_after;
                    if Instant::now() >= deadline {
                        tracing::warn!(
                            job_id = %job.job_id,
                            fence = job.fence,
                            "no lease renewal succeeded for {}s: fencing this release job's run",
                            timing.self_fence_after.as_secs_f64()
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
    pub fn new(state: &State, mode: ReleaseJobsMode) -> Self {
        Self {
            jobs: state
                .release_jobs()
                .with_retries(mode == ReleaseJobsMode::On),
            state: state.clone(),
        }
    }
}

impl Component for ReleaseJobWatchdog {
    fn info(&self) -> ComponentInfo {
        "forest-server/release-job-watchdog".into()
    }

    async fn run(&self, cancellation_token: CancellationToken) -> Result<(), MadError> {
        match self.jobs.stale_offered_count().await {
            Ok(stale) => tracing::info!(
                stale,
                "offered release jobs waiting to be withdrawn (their release left the queue): \
                 {stale}"
            ),
            Err(e) => tracing::warn!("could not count stale offered release jobs: {e:#}"),
        }
        let mut interval = tokio::time::interval(WATCHDOG_EVERY);
        interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        loop {
            tokio::select! {
                _ = cancellation_token.cancelled() => break,
                _ = interval.tick() => {}
            }
            match self.jobs.expire_overdue().await {
                Ok(expired) => {
                    for e in expired {
                        if let AfterInterrupt::Failed { error } = &e.after {
                            crate::release_reaper::notify_failed(&self.state, e.release_id, error)
                                .await;
                        }
                    }
                }
                Err(e) => tracing::error!("release job watchdog error: {e:#}"),
            }
            if let Err(e) = self.jobs.withdraw_stale().await {
                tracing::error!("release job watchdog error: {e:#}");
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
