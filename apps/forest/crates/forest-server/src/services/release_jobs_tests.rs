use std::sync::atomic::{AtomicUsize, Ordering};

use super::*;
use crate::actor::Actor;
use crate::domains::release_job::MAX_ATTEMPTS;
use crate::release_drain::INTERRUPT_GRACE;
use crate::services::release_event_store::CreateReleaseParams;

#[test]
fn the_default_run_cap_ends_before_the_state_credential() {
    assert!(
        DEFAULT_RUN_CAP + Duration::from_secs(30 * 60)
            <= crate::destinations::terraform_credentials::RUNNER_TTL
    );
}

#[test]
fn holder_dies_before_its_lease_can_expire() {
    assert!(SELF_FENCE_AFTER + INTERRUPT_GRACE + KILL_MARGIN < LEASE + EXPIRY_GRACE);
    assert!(HEARTBEAT_TIMEOUT < HEARTBEAT_EVERY);
    assert!(HEARTBEAT_EVERY * 2 < SELF_FENCE_AFTER);
}

async fn jobs() -> ReleaseJobs {
    let url = std::env::var("DATABASE_URL").expect("DATABASE_URL — see apps/forest/CLAUDE.md");
    let db = PgPool::connect(&url).await.expect("connect");
    jobs_in(db).await
}

async fn pick_past_concurrent_locks(jobs: &ReleaseJobs, expected: &[Uuid]) -> Vec<Uuid> {
    let mut picked = Vec::new();
    for _ in 0..50 {
        picked = jobs
            .releases
            .pick_queued_releases(1000)
            .await
            .unwrap()
            .into_iter()
            .map(|r| r.release_id)
            .collect();
        if expected.iter().all(|id| picked.contains(id)) {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    picked
}

async fn jobs_in(db: PgPool) -> ReleaseJobs {
    let nats_url = std::env::var("NATS_URL").unwrap_or_else(|_| "nats://127.0.0.1:4222".into());
    let nats = async_nats::connect(nats_url).await.expect("nats");
    let events = EventStore::new(db.clone());
    ReleaseJobs::new(
        db.clone(),
        events.clone(),
        ReleaseEventStore { db, nats, events },
    )
}

async fn queued_release(jobs: &ReleaseJobs) -> Uuid {
    let db = &jobs.db;
    let suffix = Uuid::now_v7().simple().to_string();
    let org = format!("jobs-{suffix}");
    sqlx::query("INSERT INTO organisations (id, name) VALUES ($1, $2)")
        .bind(Uuid::now_v7())
        .bind(&org)
        .execute(db)
        .await
        .unwrap();
    let project: Uuid = sqlx::query_scalar(
        "INSERT INTO projects (organisation, project) VALUES ($1, 'p') RETURNING id",
    )
    .bind(&org)
    .fetch_one(db)
    .await
    .unwrap();
    let artifact = Uuid::now_v7();
    let annotation: Uuid = sqlx::query_scalar(
        "INSERT INTO annotations (slug, artifact_id, metadata, source, context, project_id, ref)
         VALUES ($1, $2, '{}', '{}', '{}', $3, '{}') RETURNING id",
    )
    .bind(&suffix)
    .bind(artifact)
    .bind(project)
    .fetch_one(db)
    .await
    .unwrap();
    let intent: Uuid = sqlx::query_scalar(
        "INSERT INTO release_intents (artifact, annotation_id, project_id) VALUES ($1, $2, $3)
         RETURNING id",
    )
    .bind(artifact)
    .bind(annotation)
    .bind(project)
    .fetch_one(db)
    .await
    .unwrap();
    let release = Uuid::now_v7();
    sqlx::query(
        "WITH e AS (
             INSERT INTO environments(organisation,name) VALUES($4,'dev') RETURNING id
         ), d AS (
             INSERT INTO destinations(name,environment,organisation,type_organisation,type_name,type_version,metadata,environment_id)
             SELECT $4,'dev',$4,'forest','noop',1,'{}',id FROM e RETURNING id
         )
         INSERT INTO release_states
             (release_id, release_intent_id, project_id, destination_id, artifact_id, status)
         SELECT $1, $2, $3, id, $5, 'QUEUED' FROM d",
    )
    .bind(release)
    .bind(intent)
    .bind(project)
    .bind(&org)
    .bind(artifact)
    .execute(db)
    .await
    .unwrap();
    release
}

async fn claimed(jobs: &ReleaseJobs) -> (Uuid, JobScope) {
    let release = queued_release(jobs).await;
    let job = jobs
        .offer_and_claim(release, JobKind::Apply, "embedded:test", "in-process")
        .await
        .unwrap()
        .expect("claimed");
    (release, job)
}

#[tokio::test]
async fn stale_scheduler_refusal_cannot_fail_another_replicas_running_job() {
    let jobs = jobs().await;
    let (release, _) = claimed(&jobs).await;
    jobs.releases
        .reject_queued(release, "stale refusal".into())
        .await
        .unwrap();
    assert_eq!(status(&jobs, release).await, "RUNNING");
}

async fn validation_release(jobs: &ReleaseJobs) -> (Uuid, Uuid) {
    let db = &jobs.db;
    let suffix = Uuid::now_v7().simple().to_string();
    let org = format!("validation-{suffix}");
    sqlx::query("INSERT INTO organisations (id, name) VALUES ($1, $2)")
        .bind(Uuid::now_v7())
        .bind(&org)
        .execute(db)
        .await
        .unwrap();
    let project: Uuid = sqlx::query_scalar(
        "INSERT INTO projects (organisation, project) VALUES ($1, 'p') RETURNING id",
    )
    .bind(&org)
    .fetch_one(db)
    .await
    .unwrap();
    let artifact = Uuid::now_v7();
    let annotation: Uuid = sqlx::query_scalar(
        "INSERT INTO annotations (slug, artifact_id, metadata, source, context, project_id, ref)
         VALUES ($1, $2, '{}', '{}', '{}', $3, '{}') RETURNING id",
    )
    .bind(&suffix)
    .bind(artifact)
    .bind(project)
    .fetch_one(db)
    .await
    .unwrap();
    let intent: Uuid = sqlx::query_scalar(
        "INSERT INTO release_intents (artifact, annotation_id, project_id) VALUES ($1, $2, $3)
         RETURNING id",
    )
    .bind(artifact)
    .bind(annotation)
    .bind(project)
    .fetch_one(db)
    .await
    .unwrap();
    let destination: Uuid = sqlx::query_scalar(
        "WITH e AS (
             INSERT INTO environments(organisation,name) VALUES($1,'dev') RETURNING id
         )
         INSERT INTO destinations(name,environment,organisation,type_organisation,type_name,type_version,metadata,environment_id)
         SELECT $2,'dev',$1,'forest','terraform',1,'{}',id FROM e RETURNING id",
    )
    .bind(&org)
    .bind(format!("validation-{suffix}"))
    .fetch_one(db)
    .await
    .unwrap();
    let release = jobs
        .releases
        .create_release(CreateReleaseParams {
            release_intent_id: intent,
            project_id: project,
            destination_id: destination,
            artifact_id: artifact,
            actor: Actor::ServiceAccount {
                service_account_id: Uuid::now_v7(),
            },
            force: false,
            stage_id: None,
            validation_only: true,
        })
        .await
        .unwrap();
    (release, intent)
}

#[tokio::test]
async fn validation_releases_never_enter_the_plan_or_deploy_queue() {
    let jobs = jobs().await;
    let (validation, intent) = validation_release(&jobs).await;
    let queued = queued_release(&jobs).await;

    let state = jobs.releases.get_release_state(&validation).await.unwrap();
    assert_eq!(state.status, "VALIDATING");
    assert_eq!(state.mode, "validate");

    let queued_rows = pick_past_concurrent_locks(&jobs, &[queued]).await;
    assert!(queued_rows.contains(&queued));
    assert!(
        !queued_rows.contains(&validation),
        "validation must never enter the plan/deploy queue"
    );
    assert!(
        jobs.offer_and_claim(validation, JobKind::Plan, "embedded:test", "in-process")
            .await
            .unwrap()
            .is_none()
    );

    jobs.releases
        .emit_event(
            validation,
            ReleaseEventType::Succeeded,
            EventPayload::default(),
            None,
        )
        .await
        .unwrap();
    assert_eq!(status(&jobs, validation).await, "SUCCEEDED");
    let intent_status: String =
        sqlx::query_scalar("SELECT status FROM release_intents WHERE id = $1")
            .bind(intent)
            .fetch_one(&jobs.db)
            .await
            .unwrap();
    assert_eq!(intent_status, "SUCCEEDED");
}

#[tokio::test]
async fn a_validation_stops_reaping_while_heartbeating_and_reaps_when_stale() {
    let jobs = jobs().await;
    let (validation, _) = validation_release(&jobs).await;
    sqlx::query(
        "UPDATE release_states SET last_heartbeat_at = now() - interval '10 minutes'
         WHERE release_id = $1",
    )
    .bind(validation)
    .execute(&jobs.db)
    .await
    .unwrap();
    jobs.releases
        .heartbeat_validation(&validation)
        .await
        .unwrap();
    let stuck = jobs.releases.find_stuck_validations(60).await.unwrap();
    assert!(!stuck.iter().any(|row| row.release_id == validation));

    sqlx::query(
        "UPDATE release_states SET last_heartbeat_at = now() - interval '10 minutes'
         WHERE release_id = $1",
    )
    .bind(validation)
    .execute(&jobs.db)
    .await
    .unwrap();
    let stuck = jobs.releases.find_stuck_validations(60).await.unwrap();
    assert!(stuck.iter().any(|row| row.release_id == validation));
    jobs.releases
        .emit_event(
            validation,
            ReleaseEventType::TimedOut,
            EventPayload {
                error_message: Some("validation heartbeat stale".into()),
                ..Default::default()
            },
            None,
        )
        .await
        .unwrap();
    assert_eq!(status(&jobs, validation).await, "TIMED_OUT");
}

async fn status(jobs: &ReleaseJobs, release: Uuid) -> String {
    sqlx::query_scalar("SELECT status FROM release_states WHERE release_id = $1")
        .bind(release)
        .fetch_one(&jobs.db)
        .await
        .unwrap()
}

async fn job_state(jobs: &ReleaseJobs, job: &JobScope) -> String {
    sqlx::query_scalar("SELECT state FROM release_jobs WHERE id = $1")
        .bind(&job.job_id)
        .fetch_one(&jobs.db)
        .await
        .unwrap()
}

async fn lease_ends_in(jobs: &ReleaseJobs, job: &JobScope, secs: f64) {
    sqlx::query(
        "UPDATE release_jobs SET leased_until = now() + make_interval(secs => $2) WHERE id = $1",
    )
    .bind(&job.job_id)
    .bind(secs)
    .execute(&jobs.db)
    .await
    .unwrap();
}

async fn leased_until(jobs: &ReleaseJobs, job: &JobScope) -> DateTime<Utc> {
    sqlx::query_scalar("SELECT leased_until FROM release_jobs WHERE id = $1")
        .bind(&job.job_id)
        .fetch_one(&jobs.db)
        .await
        .unwrap()
}

fn is_deadlock(e: &anyhow::Error) -> bool {
    format!("{e:?}").contains("40P01")
}

#[tokio::test]
async fn a_claim_moves_the_release_to_running_with_the_old_runner_id() {
    let jobs = jobs().await;
    let (release, job) = claimed(&jobs).await;
    assert_eq!(job.fence, 2);
    assert_eq!(status(&jobs, release).await, "RUNNING");
    let runner: Option<String> =
        sqlx::query_scalar("SELECT runner_id FROM release_states WHERE release_id = $1")
            .bind(release)
            .fetch_one(&jobs.db)
            .await
            .unwrap();
    assert_eq!(runner.as_deref(), Some("in-process"));
    assert_eq!(job_state(&jobs, &job).await, "claimed");
}

#[tokio::test]
async fn two_concurrent_claims_have_one_winner() {
    let jobs = jobs().await;
    for _ in 0..10 {
        let release = queued_release(&jobs).await;
        let (a, b) = tokio::join!(
            jobs.offer_and_claim(release, JobKind::Apply, "embedded:a", "in-process"),
            jobs.offer_and_claim(release, JobKind::Apply, "embedded:b", "in-process"),
        );
        let won = [&a, &b].iter().filter(|r| matches!(r, Ok(Some(_)))).count();
        assert_eq!(won, 1, "{a:?} / {b:?}");
        assert!(
            a.is_ok() && b.is_ok(),
            "losing a claim race is not an error: {a:?} / {b:?}"
        );
        assert_eq!(status(&jobs, release).await, "RUNNING");
    }
}

#[tokio::test]
async fn a_release_that_left_the_queue_is_not_claimed() {
    let jobs = jobs().await;
    let release = queued_release(&jobs).await;
    jobs.releases
        .emit_event(
            release,
            ReleaseEventType::Cancelled,
            EventPayload::default(),
            None,
        )
        .await
        .unwrap();
    assert!(
        jobs.offer_and_claim(release, JobKind::Plan, "embedded:a", "in-process")
            .await
            .unwrap()
            .is_none()
    );
    let jobs_for_release: i64 =
        sqlx::query_scalar("SELECT count(*) FROM release_jobs WHERE release_state_id = $1")
            .bind(release)
            .fetch_one(&jobs.db)
            .await
            .unwrap();
    assert_eq!(jobs_for_release, 0);
}

#[tokio::test]
async fn a_fresh_lease_is_renewed_and_not_expired() {
    let jobs = jobs().await;
    let (release, job) = claimed(&jobs).await;
    assert!(jobs.heartbeat(&job).await.unwrap());
    assert_eq!(jobs.expire(&job).await.unwrap(), None);
    assert_eq!(status(&jobs, release).await, "RUNNING");
}

#[tokio::test]
async fn a_heartbeat_after_expiry_finds_the_lease_gone() {
    let jobs = jobs().await;
    let (release, job) = claimed(&jobs).await;
    lease_ends_in(&jobs, &job, -(EXPIRY_GRACE.as_secs_f64() + 1.0)).await;
    assert_eq!(
        jobs.expire(&job).await.unwrap().map(|e| e.release_id),
        Some(release)
    );
    assert!(!jobs.heartbeat(&job).await.unwrap());
    assert_eq!(job_state(&jobs, &job).await, "interrupted");
    assert_eq!(status(&jobs, release).await, "FAILED");
}

#[tokio::test]
async fn a_lapsed_lease_is_not_renewed_even_before_it_is_expired() {
    let jobs = jobs().await;
    let (_, job) = claimed(&jobs).await;
    lease_ends_in(&jobs, &job, -1.0).await;
    assert!(!jobs.heartbeat(&job).await.unwrap());
}

#[tokio::test]
async fn an_expire_racing_a_heartbeat_loses_while_the_lease_is_fresh() {
    let jobs = jobs().await;
    for _ in 0..20 {
        let (release, job) = claimed(&jobs).await;
        let (renewed, expired) = tokio::join!(jobs.heartbeat(&job), jobs.expire(&job));
        assert!(renewed.unwrap());
        assert_eq!(expired.unwrap(), None);
        assert_eq!(status(&jobs, release).await, "RUNNING");
    }
}

#[tokio::test]
async fn completing_with_a_dead_fence_is_refused() {
    let jobs = jobs().await;
    let (release, job) = claimed(&jobs).await;
    let stale = JobScope {
        fence: job.fence - 1,
        ..job.clone()
    };
    assert_eq!(
        jobs.complete(&stale, Outcome::Succeeded, None)
            .await
            .unwrap(),
        Completion::Refused
    );
    assert_eq!(job_state(&jobs, &job).await, "claimed");
    assert_eq!(status(&jobs, release).await, "RUNNING");

    assert_eq!(
        jobs.complete(&job, Outcome::Succeeded, None).await.unwrap(),
        Completion::Released
    );
    assert_eq!(status(&jobs, release).await, "SUCCEEDED");
    assert_eq!(
        jobs.complete(&job, Outcome::Failed, Some("late".into()))
            .await
            .unwrap(),
        Completion::Refused
    );
    assert_eq!(status(&jobs, release).await, "SUCCEEDED");
}

#[tokio::test]
async fn a_failed_job_releases_only_its_own_terraform_locks() {
    let jobs = jobs().await;
    let (release, job) = claimed(&jobs).await;
    let (mine, other) = (
        format!("s-{}", Uuid::now_v7()),
        format!("s-{}", Uuid::now_v7()),
    );
    for (state, principal) in [
        (&mine, job.principal()),
        (
            &other,
            terraform_locks::job_principal(&job.job_id, job.fence + 1),
        ),
    ] {
        sqlx::query(
            "INSERT INTO terraform_state_locks (state_id, lock_id, principal) VALUES ($1, 'l', $2)",
        )
        .bind(state)
        .bind(principal)
        .execute(&jobs.db)
        .await
        .unwrap();
    }
    assert_eq!(
        jobs.complete(&job, Outcome::Failed, Some("boom".into()))
            .await
            .unwrap(),
        Completion::Released
    );
    assert_eq!(status(&jobs, release).await, "FAILED");
    let left: Vec<String> =
        sqlx::query_scalar("SELECT state_id FROM terraform_state_locks WHERE state_id IN ($1, $2)")
            .bind(&mine)
            .bind(&other)
            .fetch_all(&jobs.db)
            .await
            .unwrap();
    assert_eq!(left, vec![other]);
}

#[tokio::test]
async fn expiry_compare_deletes_only_the_dead_fences_lock() {
    let jobs = jobs().await;
    let (_, job) = claimed(&jobs).await;
    let (mine, operator) = (
        format!("s-{}", Uuid::now_v7()),
        format!("s-{}", Uuid::now_v7()),
    );
    for (state, principal) in [(&mine, job.principal()), (&operator, "alice".to_string())] {
        sqlx::query(
            "INSERT INTO terraform_state_locks (state_id, lock_id, principal) VALUES ($1, 'l', $2)",
        )
        .bind(state)
        .bind(principal)
        .execute(&jobs.db)
        .await
        .unwrap();
    }
    lease_ends_in(&jobs, &job, -(EXPIRY_GRACE.as_secs_f64() + 1.0)).await;
    jobs.expire(&job).await.unwrap().expect("expired");
    let left: Vec<String> =
        sqlx::query_scalar("SELECT state_id FROM terraform_state_locks WHERE state_id IN ($1, $2)")
            .bind(&mine)
            .bind(&operator)
            .fetch_all(&jobs.db)
            .await
            .unwrap();
    assert_eq!(left, vec![operator]);
}

#[tokio::test]
async fn complete_and_cancel_never_deadlock_and_end_the_release_once() {
    let jobs = jobs().await;
    for _ in 0..50 {
        let (release, job) = claimed(&jobs).await;
        let (completed, cancelled) = tokio::join!(
            jobs.complete(&job, Outcome::Succeeded, None),
            jobs.releases.emit_event(
                release,
                ReleaseEventType::Cancelled,
                EventPayload::default(),
                None
            ),
        );
        if let Err(e) = &completed {
            panic!("complete failed: {e:?}");
        }
        if let Err(e) = &cancelled {
            assert!(!is_deadlock(e), "{e:?}");
            assert!(e.downcast_ref::<InvalidTransition>().is_some(), "{e:?}");
        }
        let status = status(&jobs, release).await;
        assert!(
            matches!(status.as_str(), "SUCCEEDED" | "CANCELLED"),
            "{status}"
        );
        assert_eq!(cancelled.is_ok(), status == "CANCELLED");
        let expected = if status == "CANCELLED" {
            Completion::JobOnly
        } else {
            Completion::Released
        };
        assert_eq!(
            completed.unwrap(),
            expected,
            "only the outcome that ended the release is announced"
        );
        let events: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM release_events
             WHERE release_id = $1 AND event_type IN ('release.succeeded', 'release.cancelled')",
        )
        .bind(release)
        .fetch_one(&jobs.db)
        .await
        .unwrap();
        assert_eq!(events, 1);
    }
}

#[tokio::test]
async fn complete_and_expire_at_the_boundary_have_exactly_one_winner() {
    let jobs = jobs().await;
    let grace = EXPIRY_GRACE.as_secs_f64();
    for offset in [-(grace + 1.0), -grace, -(grace - 1.0)] {
        for _ in 0..10 {
            let (release, job) = claimed(&jobs).await;
            lease_ends_in(&jobs, &job, offset).await;
            let (completed, expired) = tokio::join!(
                jobs.complete(&job, Outcome::Succeeded, None),
                jobs.expire(&job)
            );
            let completed = completed.unwrap() == Completion::Released;
            let expired = expired.unwrap().is_some();
            assert!(completed ^ expired, "offset {offset}: both or neither won");
            if offset > -grace {
                assert!(completed, "a lease inside its grace cannot be expired");
            }
            let (job_state, status) = (job_state(&jobs, &job).await, status(&jobs, release).await);
            match completed {
                true => assert_eq!(
                    (job_state.as_str(), status.as_str()),
                    ("succeeded", "SUCCEEDED")
                ),
                false => assert_eq!(
                    (job_state.as_str(), status.as_str()),
                    ("interrupted", "FAILED")
                ),
            }
        }
    }
}

#[tokio::test]
async fn holder_writes_are_refused_once_the_fence_is_dead() {
    let jobs = jobs().await;
    let (release, job) = claimed(&jobs).await;
    jobs.write_plan_output(&job, release, "plan v1")
        .await
        .unwrap();
    jobs.record_apply_started(&job).await.unwrap();
    let started: Option<DateTime<Utc>> =
        sqlx::query_scalar("SELECT apply_started_at FROM release_jobs WHERE id = $1")
            .bind(&job.job_id)
            .fetch_one(&jobs.db)
            .await
            .unwrap();
    assert!(started.is_some());

    lease_ends_in(&jobs, &job, -(EXPIRY_GRACE.as_secs_f64() + 1.0)).await;
    jobs.expire(&job).await.unwrap().expect("expired");

    let e = jobs
        .write_plan_output(&job, release, "plan v2")
        .await
        .unwrap_err();
    assert!(is_fenced(&e), "{e:?}");
    let e = jobs.record_apply_started(&job).await.unwrap_err();
    assert!(is_fenced(&e), "{e:?}");
    let output: Option<String> =
        sqlx::query_scalar("SELECT plan_output FROM release_states WHERE release_id = $1")
            .bind(release)
            .fetch_one(&jobs.db)
            .await
            .unwrap();
    assert_eq!(output.as_deref(), Some("plan v1"));
}

#[tokio::test]
async fn replaying_the_projection_never_moves_a_row_backwards() {
    let jobs = jobs().await;
    let (_, job) = claimed(&jobs).await;
    lease_ends_in(&jobs, &job, 3600.0).await;
    let renewed = leased_until(&jobs, &job).await;

    let mut conn = jobs.db.acquire().await.unwrap();
    let events = jobs
        .events
        .read_stream_all(&format!("forest-release-job-{}", job.job_id), 0)
        .await
        .unwrap();
    for recorded in &events {
        let event: ReleaseJobEvent = serde_json::from_value(recorded.data.clone()).unwrap();
        apply_release_job(&job.job_id, recorded.stream_version, &event, &mut conn)
            .await
            .unwrap();
        apply_release_job(&job.job_id, recorded.stream_version, &event, &mut conn)
            .await
            .unwrap();
    }
    assert_eq!(leased_until(&jobs, &job).await, renewed);
    assert_eq!(job_state(&jobs, &job).await, "claimed");

    jobs.complete(&job, Outcome::Succeeded, None).await.unwrap();
    let claim = events.last().unwrap();
    let event: ReleaseJobEvent = serde_json::from_value(claim.data.clone()).unwrap();
    apply_release_job(&job.job_id, claim.stream_version, &event, &mut conn)
        .await
        .unwrap();
    assert_eq!(job_state(&jobs, &job).await, "succeeded");
}

fn job() -> JobScope {
    JobScope {
        job_id: "test/1".into(),
        fence: 2,
    }
}

#[tokio::test(start_paused = true)]
async fn a_holder_whose_renewals_hang_fences_itself_after_the_limit() {
    let keeper = LeaseKeeper::start_with(
        |_| std::future::pending::<anyhow::Result<bool>>(),
        job(),
        Instant::now(),
    );
    tokio::time::sleep(SELF_FENCE_AFTER - Duration::from_secs(1)).await;
    assert!(!keeper.lost.is_cancelled());
    tokio::time::sleep(Duration::from_secs(2)).await;
    assert!(keeper.lost.is_cancelled());
}

#[tokio::test(start_paused = true)]
async fn the_self_fence_clock_runs_from_when_a_renewal_was_sent() {
    let calls = Arc::new(AtomicUsize::new(0));
    let keeper = LeaseKeeper::start_with(
        {
            let calls = calls.clone();
            move |_| {
                let first = calls.fetch_add(1, Ordering::SeqCst) == 0;
                async move {
                    if first {
                        tokio::time::sleep(HEARTBEAT_TIMEOUT - Duration::from_secs(1)).await;
                        Ok(true)
                    } else {
                        std::future::pending().await
                    }
                }
            }
        },
        job(),
        Instant::now(),
    );
    let first_sent = HEARTBEAT_EVERY;
    tokio::time::sleep(first_sent + SELF_FENCE_AFTER - Duration::from_secs(1)).await;
    assert!(!keeper.lost.is_cancelled());
    tokio::time::sleep(Duration::from_secs(2)).await;
    assert!(keeper.lost.is_cancelled());
}

#[tokio::test(start_paused = true)]
async fn a_holder_that_keeps_renewing_keeps_running() {
    let keeper = LeaseKeeper::start_with(|_| async { Ok(true) }, job(), Instant::now());
    tokio::time::sleep(Duration::from_secs(600)).await;
    assert!(!keeper.lost.is_cancelled());
}

#[tokio::test(start_paused = true)]
async fn a_holder_told_its_lease_is_gone_stops_at_once() {
    let keeper = LeaseKeeper::start_with(|_| async { Ok(false) }, job(), Instant::now());
    tokio::time::sleep(HEARTBEAT_EVERY + Duration::from_millis(10)).await;
    assert!(keeper.lost.is_cancelled());
}

/// A queued release left behind would be swept by every later test's
/// scheduler and crowd `pick_queued_releases`.
async fn retire(jobs: &ReleaseJobs, release: Uuid) {
    sqlx::query(
        "UPDATE release_states SET status = 'CANCELLED', completed_at = now(), updated_at = now()
         WHERE release_id = $1 AND status = 'QUEUED'",
    )
    .bind(release)
    .execute(&jobs.db)
    .await
    .unwrap();
}

async fn retrying() -> ReleaseJobs {
    jobs().await.with_retries(true)
}

async fn expire_now(jobs: &ReleaseJobs, job: &JobScope) -> AfterInterrupt {
    lease_ends_in(jobs, job, -(EXPIRY_GRACE.as_secs_f64() + 1.0)).await;
    jobs.expire(job).await.unwrap().expect("expired").after
}

async fn jobs_of(jobs: &ReleaseJobs, release: Uuid) -> Vec<(i32, String)> {
    sqlx::query_as(
        "SELECT attempt, state FROM release_jobs WHERE release_state_id = $1 ORDER BY attempt",
    )
    .bind(release)
    .fetch_all(&jobs.db)
    .await
    .unwrap()
}

async fn error_of(jobs: &ReleaseJobs, release: Uuid) -> Option<String> {
    sqlx::query_scalar("SELECT error_message FROM release_states WHERE release_id = $1")
        .bind(release)
        .fetch_one(&jobs.db)
        .await
        .unwrap()
}

async fn claim_again(jobs: &ReleaseJobs, release: Uuid) -> JobScope {
    jobs.offer_and_claim(release, JobKind::Apply, "embedded:test", "in-process")
        .await
        .unwrap()
        .expect("claimed")
}

async fn lock_for(jobs: &ReleaseJobs, release: Uuid, principal: &str) -> String {
    let state_id = format!("test.retry.{}", Uuid::now_v7());
    sqlx::query(
        "INSERT INTO terraform_state_locks (state_id, lock_id, operation, principal, release_id)
         VALUES ($1, 'l', 'OperationTypeApply', $2, $3)",
    )
    .bind(&state_id)
    .bind(principal)
    .bind(release)
    .execute(&jobs.db)
    .await
    .unwrap();
    state_id
}

async fn lock_exists(jobs: &ReleaseJobs, state_id: &str) -> bool {
    sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM terraform_state_locks WHERE state_id = $1)")
        .bind(state_id)
        .fetch_one(&jobs.db)
        .await
        .unwrap()
}

async fn display_notices(jobs: &ReleaseJobs, release: Uuid) -> Vec<mire::RecordedEvent> {
    let intent =
        sqlx::query_scalar("SELECT release_intent_id FROM release_states WHERE release_id = $1")
            .bind(release)
            .fetch_one(&jobs.db)
            .await
            .unwrap();
    jobs.events
        .read_stream(
            &crate::domains::release_intent_display::stream_id(intent),
            mire::StreamQuery::default(),
        )
        .await
        .unwrap()
}

#[tokio::test]
async fn rolled_back_display_notice_is_not_visible_and_repeated_keys_are_coalesced() {
    use crate::persistence::repositories::release_intent_display_capture::capture;

    let jobs = jobs().await;
    let release = queued_release(&jobs).await;
    let (intent, project, org): (Uuid, Uuid, Uuid) = sqlx::query_as(
        "SELECT i.id, p.id, o.id FROM release_states s
         JOIN release_intents i ON i.id = s.release_intent_id
         JOIN projects p ON p.id = i.project_id JOIN organisations o ON o.name = p.organisation
         WHERE s.release_id = $1",
    )
    .bind(release)
    .fetch_one(&jobs.db)
    .await
    .unwrap();

    let mut rolled_back = jobs.events.begin_transaction().await.unwrap();
    capture(&mut rolled_back, &[intent]).await.unwrap();
    assert!(display_notices(&jobs, release).await.is_empty());
    rolled_back.rollback().await.unwrap();

    let mut committed = jobs.events.begin_transaction().await.unwrap();
    capture(&mut committed, &[intent, intent]).await.unwrap();
    committed.commit().await.unwrap();
    let notices = display_notices(&jobs, release).await;
    assert_eq!(notices.len(), 1);
    assert_eq!(
        notices[0].data,
        serde_json::json!({"org_id": org, "project_id": project, "intent_id": intent})
    );
}

#[tokio::test]
async fn an_expired_job_requeues_its_release_with_the_next_attempt_offered() {
    let jobs = retrying().await;
    let (release, job) = claimed(&jobs).await;

    assert_eq!(
        expire_now(&jobs, &job).await,
        AfterInterrupt::Requeued { attempt: 2 }
    );
    assert_eq!(status(&jobs, release).await, "QUEUED");
    assert_eq!(
        jobs_of(&jobs, release).await,
        vec![(1, "interrupted".into()), (2, "offered".into())]
    );
    let requeues = jobs.releases.requeues(&[release]).await.unwrap();
    assert_eq!(requeues[&release].len(), 1);
    assert!(
        requeues[&release][0].starts_with("attempt 1 interrupted: apply"),
        "{:?}",
        requeues[&release]
    );
    assert_eq!(jobs.retry_attempt(release).await.unwrap(), Some(2));
    let notices = display_notices(&jobs, release).await;
    assert_eq!(notices.len(), 2, "one notice for claim, one for requeue");
    assert_eq!(notices[1].stream_version, 2);

    let next = claim_again(&jobs, release).await;
    assert_eq!(next.job_id, job_id(release, 2));
    assert_eq!(status(&jobs, release).await, "RUNNING");
    assert_eq!(jobs.retry_attempt(release).await.unwrap(), None);
}

async fn queued_native_plan(jobs: &ReleaseJobs, intake: bool) -> Uuid {
    let release = queued_release(jobs).await;
    let mut plan = serde_json::json!({"type": "plan", "native_receipt": "a".repeat(64)});
    if intake {
        plan["native_intake"] = serde_json::json!("b".repeat(64));
    }
    sqlx::query(
        "WITH r AS (
             UPDATE release_states SET mode = 'plan', stage_id = 'plan-site'
             WHERE release_id = $1 RETURNING release_intent_id
         )
         UPDATE release_intents SET stages = $2 FROM r WHERE id = r.release_intent_id",
    )
    .bind(release)
    .bind(serde_json::json!({"plan-site": plan}))
    .execute(&jobs.db)
    .await
    .unwrap();
    release
}

#[tokio::test]
async fn a_scheduler_racing_intake_recovery_never_gets_a_second_execution_lease() {
    let jobs = retrying().await;
    for reason in [InterruptReason::Drained, InterruptReason::LeaseExpired] {
        let release = queued_native_plan(&jobs, true).await;
        // B has passed dispatch's retry check before A claims the intake.
        assert_eq!(jobs.retry_attempt(release).await.unwrap(), None);
        let first = jobs
            .offer_and_claim(release, JobKind::Plan, "embedded:a", "in-process")
            .await
            .unwrap()
            .expect("first intake claim");
        let lock = lock_for(&jobs, release, &first.principal()).await;
        let recover = async {
            match reason {
                InterruptReason::Drained => jobs
                    .interrupt(&first, reason, TofuExit::Graceful)
                    .await
                    .unwrap()
                    .expect("interrupted"),
                InterruptReason::LeaseExpired => expire_now(&jobs, &first).await,
            }
        };
        let (after, stale_claim) = tokio::join!(
            recover,
            jobs.offer_and_claim(release, JobKind::Plan, "embedded:b", "in-process"),
        );
        assert_eq!(stale_claim.unwrap(), None);
        assert!(matches!(after, AfterInterrupt::Failed { .. }));
        assert_eq!(status(&jobs, release).await, "FAILED");
        assert!(!lock_exists(&jobs, &lock).await);
        assert!(jobs.releases.requeues(&[release]).await.unwrap().is_empty());
        assert_eq!(
            jobs_of(&jobs, release).await,
            vec![(1, "interrupted".into())]
        );
    }
}

#[tokio::test]
async fn a_stale_scheduler_cannot_claim_an_intake_requeued_by_an_older_replica() {
    let jobs = retrying().await;
    for intake in [true, false] {
        let release = queued_native_plan(&jobs, intake).await;
        let first = jobs
            .offer_and_claim(release, JobKind::Plan, "embedded:a", "in-process")
            .await
            .unwrap()
            .expect("first plan claim");
        let after = expire_now(&jobs, &first).await;
        let claim = || jobs.offer_and_claim(release, JobKind::Plan, "embedded:b", "in-process");
        if !intake {
            // A native receipt alone does not make an ordinary plan single-use.
            assert_eq!(after, AfterInterrupt::Requeued { attempt: 2 });
            assert_eq!(claim().await.unwrap().unwrap().job_id, job_id(release, 2));
            continue;
        }
        // Simulate both forms of a legacy requeue. A fresh scheduler might
        // spot the open retry, but a stale scheduler goes straight to claim.
        requeue(&jobs, release).await;
        assert_eq!(claim().await.unwrap(), None);
        offer_attempt(&jobs, release, 2).await;
        assert_eq!(claim().await.unwrap(), None);
        assert_eq!(state_of(&jobs, &job_id(release, 2)).await, "offered");
        assert_eq!(claimed_jobs(&jobs, release).await, 0);
        retire(&jobs, release).await;
    }
}

#[tokio::test]
async fn without_retries_an_expired_job_fails_its_release_as_before() {
    let jobs = jobs().await;
    let (release, job) = claimed(&jobs).await;
    assert_eq!(
        expire_now(&jobs, &job).await,
        AfterInterrupt::Failed {
            error: LEASE_EXPIRED.into()
        }
    );
    assert_eq!(status(&jobs, release).await, "FAILED");
    assert_eq!(jobs_of(&jobs, release).await.len(), 1);
}

#[tokio::test]
async fn a_holder_stopped_by_its_drain_requeues_its_release() {
    let jobs = retrying().await;
    let (release, job) = claimed(&jobs).await;
    let after = jobs
        .interrupt(&job, InterruptReason::Drained, TofuExit::Graceful)
        .await
        .unwrap();
    assert_eq!(after, Some(AfterInterrupt::Requeued { attempt: 2 }));
    assert_eq!(status(&jobs, release).await, "QUEUED");
    let reason = &jobs.releases.requeues(&[release]).await.unwrap()[&release][0];
    assert!(
        reason.contains("shut down") && reason.contains("graceful"),
        "{reason}"
    );

    assert_eq!(
        jobs.interrupt(&job, InterruptReason::Drained, TofuExit::Graceful)
            .await
            .unwrap(),
        None,
        "a second report from the old fence is refused"
    );
    retire(&jobs, release).await;
}

#[tokio::test]
async fn the_attempt_cap_fails_the_release_and_names_the_attempts() {
    let jobs = retrying().await;
    let (release, mut job) = claimed(&jobs).await;
    for attempt in 2..=MAX_ATTEMPTS {
        assert_eq!(
            expire_now(&jobs, &job).await,
            AfterInterrupt::Requeued { attempt }
        );
        job = claim_again(&jobs, release).await;
    }
    let after = expire_now(&jobs, &job).await;
    let AfterInterrupt::Failed { error } = after else {
        panic!("the third interruption fails the release, got {after:?}");
    };
    assert!(
        error.starts_with(&format!("interrupted {MAX_ATTEMPTS} times; last: ")),
        "{error}"
    );
    assert_eq!(status(&jobs, release).await, "FAILED");
    assert_eq!(error_of(&jobs, release).await, Some(error));
    assert_eq!(jobs_of(&jobs, release).await.len(), MAX_ATTEMPTS as usize);
}

#[tokio::test]
async fn after_an_attempt_that_started_applying_only_one_more_follows() {
    let jobs = retrying().await;
    let (release, job) = claimed(&jobs).await;
    jobs.record_apply_started(&job).await.unwrap();
    assert_eq!(
        expire_now(&jobs, &job).await,
        AfterInterrupt::Requeued { attempt: 2 }
    );

    let verify = claim_again(&jobs, release).await;
    assert!(jobs.prior_apply_started(&verify).await.unwrap());
    let after = expire_now(&jobs, &verify).await;
    assert!(
        matches!(&after, AfterInterrupt::Failed { error } if error.starts_with("interrupted 2 times")),
        "{after:?}"
    );
    assert_eq!(status(&jobs, release).await, "FAILED");
}

#[tokio::test]
async fn the_dead_fences_lock_is_deleted_before_the_requeue_commits() {
    let jobs = retrying().await;
    let (release, job) = claimed(&jobs).await;
    let dead = lock_for(&jobs, release, &job.principal()).await;
    let other = lock_for(&jobs, release, "operator:someone").await;
    lease_ends_in(&jobs, &job, -(EXPIRY_GRACE.as_secs_f64() + 1.0)).await;

    let mut held = jobs.db.begin().await.unwrap();
    sqlx::query("SELECT 1 FROM terraform_state_locks WHERE state_id = $1 FOR UPDATE")
        .bind(&dead)
        .execute(&mut *held)
        .await
        .unwrap();
    let expiring = tokio::spawn({
        let (jobs, job) = (jobs.clone(), job.clone());
        async move { jobs.expire(&job).await }
    });
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert!(
        !expiring.is_finished(),
        "the requeue waits for the lock row"
    );
    assert_eq!(
        status(&jobs, release).await,
        "RUNNING",
        "nothing of the requeue is visible before the lock is gone"
    );
    assert_eq!(jobs_of(&jobs, release).await.len(), 1);
    held.rollback().await.unwrap();

    let after = expiring.await.unwrap().unwrap().expect("expired").after;
    assert_eq!(after, AfterInterrupt::Requeued { attempt: 2 });
    assert!(!lock_exists(&jobs, &dead).await);
    assert!(
        lock_exists(&jobs, &other).await,
        "only the dead fence's lock goes"
    );
    retire(&jobs, release).await;
}

#[tokio::test]
async fn a_requeue_racing_a_user_cancel_never_deadlocks_and_a_cancel_first_wins() {
    let jobs = retrying().await;
    for _ in 0..30 {
        let (release, job) = claimed(&jobs).await;
        lease_ends_in(&jobs, &job, -(EXPIRY_GRACE.as_secs_f64() + 1.0)).await;
        let (expired, cancelled) = tokio::join!(
            jobs.expire(&job),
            jobs.releases.emit_event(
                release,
                ReleaseEventType::Cancelled,
                EventPayload::default(),
                None
            ),
        );
        let after = expired
            .unwrap()
            .expect("the job is interrupted either way")
            .after;
        cancelled.unwrap();
        assert_eq!(status(&jobs, release).await, "CANCELLED");
        let requeued = jobs.releases.requeues(&[release]).await.unwrap();
        match after {
            AfterInterrupt::JobOnly => {
                assert!(requeued.is_empty(), "the cancel won: no requeue");
                assert_eq!(jobs_of(&jobs, release).await.len(), 1);
            }
            AfterInterrupt::Requeued { attempt: 2 } => assert_eq!(requeued[&release].len(), 1),
            other => panic!("{other:?}"),
        }
    }
}

#[tokio::test]
async fn a_late_complete_from_the_requeued_attempt_is_refused() {
    let jobs = retrying().await;
    let (release, job) = claimed(&jobs).await;
    expire_now(&jobs, &job).await;
    assert_eq!(
        jobs.complete(&job, Outcome::Succeeded, None).await.unwrap(),
        Completion::Refused
    );
    assert_eq!(status(&jobs, release).await, "QUEUED");
    retire(&jobs, release).await;
}

#[tokio::test]
async fn complete_and_a_requeuing_expire_have_exactly_one_winner() {
    let jobs = retrying().await;
    for _ in 0..20 {
        let (release, job) = claimed(&jobs).await;
        lease_ends_in(&jobs, &job, -(EXPIRY_GRACE.as_secs_f64() + 1.0)).await;
        let (completed, expired) = tokio::join!(
            jobs.complete(&job, Outcome::Succeeded, None),
            jobs.expire(&job)
        );
        let completed = completed.unwrap() == Completion::Released;
        let expired = expired.unwrap();
        assert!(completed ^ expired.is_some(), "both or neither won");
        let expected = if completed { "SUCCEEDED" } else { "QUEUED" };
        assert_eq!(status(&jobs, release).await, expected);
        retire(&jobs, release).await;
    }
}

#[tokio::test]
async fn a_queued_retry_holds_its_target_from_other_releases() {
    let jobs = retrying().await;
    let (release, job) = claimed(&jobs).await;
    let other = Uuid::now_v7();
    sqlx::query(
        "INSERT INTO release_states
             (release_id, release_intent_id, project_id, destination_id, artifact_id, status)
         SELECT $2, release_intent_id, project_id, destination_id, artifact_id, 'QUEUED'
         FROM release_states WHERE release_id = $1",
    )
    .bind(release)
    .bind(other)
    .execute(&jobs.db)
    .await
    .unwrap();

    assert!(!jobs.retry_holds_target(other).await.unwrap());
    expire_now(&jobs, &job).await;
    assert!(jobs.retry_holds_target(other).await.unwrap());
    assert!(
        !jobs.retry_holds_target(release).await.unwrap(),
        "the retry itself is not held"
    );

    claim_again(&jobs, release).await;
    assert!(!jobs.retry_holds_target(other).await.unwrap());
    retire(&jobs, other).await;
}

#[tokio::test]
async fn requeue_reasons_are_read_past_event_types_this_code_does_not_know() {
    let jobs = retrying().await;
    let (release, job) = claimed(&jobs).await;
    sqlx::query(
        "INSERT INTO release_events (release_id, event_type, payload)
         VALUES ($1, 'release.from_the_future', '{\"reason\": \"x\"}')",
    )
    .bind(release)
    .execute(&jobs.db)
    .await
    .unwrap();
    expire_now(&jobs, &job).await;
    let requeues = jobs.releases.requeues(&[release]).await.unwrap();
    assert_eq!(requeues[&release].len(), 1);
    retire(&jobs, release).await;
}

async fn offer_attempt(jobs: &ReleaseJobs, release: Uuid, attempt: i32) {
    let id = job_id(release, attempt);
    let mut scope = jobs.events.begin_transaction().await.unwrap();
    let mut root = scope.load_or_default::<ReleaseJob>(&id).await.unwrap();
    root.execute(ReleaseJobCommand::Offer {
        organisation: "acme".into(),
        release_state_id: release,
        attempt,
        destination_id: Uuid::now_v7(),
        kind: JobKind::Apply,
        at: Utc::now(),
    })
    .unwrap();
    let events = pending(&mut root);
    scope.save(&mut root).await.unwrap();
    project_all(&id, 0, &events, &mut *scope.tx())
        .await
        .unwrap();
    scope.commit().await.unwrap();
}

async fn requeue(jobs: &ReleaseJobs, release: Uuid) {
    sqlx::query(
        "UPDATE release_states SET status = 'QUEUED', completed_at = NULL WHERE release_id = $1",
    )
    .bind(release)
    .execute(&jobs.db)
    .await
    .unwrap();
}

async fn expired(jobs: &ReleaseJobs) -> (Uuid, JobScope) {
    let (release, job) = claimed(jobs).await;
    lease_ends_in(jobs, &job, -(EXPIRY_GRACE.as_secs_f64() + 1.0)).await;
    jobs.expire(&job).await.unwrap().expect("expired");
    (release, job)
}

#[tokio::test]
async fn an_attempt_a_retrying_server_queued_is_the_one_claimed() {
    let jobs = jobs().await;
    let (release, _) = expired(&jobs).await;
    requeue(&jobs, release).await;
    offer_attempt(&jobs, release, 2).await;

    let job = jobs
        .offer_and_claim(release, JobKind::Apply, "embedded:test", "in-process")
        .await
        .unwrap()
        .expect("claimed");
    assert_eq!(job.job_id, job_id(release, 2));
    assert_eq!(job_state(&jobs, &job).await, "claimed");
    assert_eq!(status(&jobs, release).await, "RUNNING");
}

#[tokio::test]
async fn a_release_queued_again_without_an_offered_attempt_gets_the_next_one() {
    let jobs = jobs().await;
    let (release, _) = expired(&jobs).await;
    requeue(&jobs, release).await;

    let job = jobs
        .offer_and_claim(release, JobKind::Apply, "embedded:test", "in-process")
        .await
        .unwrap()
        .expect("claimed");
    assert_eq!(job.job_id, job_id(release, 2));
}

#[tokio::test]
async fn a_legacy_run_with_a_leftover_offered_job_is_still_reaped() {
    let jobs = jobs().await;
    let (release, _) = expired(&jobs).await;
    requeue(&jobs, release).await;
    offer_attempt(&jobs, release, 2).await;
    for event in [ReleaseEventType::Assigned, ReleaseEventType::Started] {
        jobs.releases
            .emit_event(release, event, EventPayload::default(), None)
            .await
            .unwrap();
    }

    let stuck = jobs.releases.find_stuck_releases(0, 0).await.unwrap();
    assert!(
        stuck.iter().any(|r| r.release_id == release),
        "an offered job holds no release, so it does not hide a legacy run from the reaper"
    );
    sqlx::query(
        "UPDATE release_states SET last_heartbeat_at = now() - interval '1 hour'
         WHERE release_id = $1",
    )
    .bind(release)
    .execute(&jobs.db)
    .await
    .unwrap();
    let stale = jobs.releases.find_stale_heartbeats(60).await.unwrap();
    assert!(stale.iter().any(|r| r.release_id == release));

    let (claimed_release, _) = claimed(&jobs).await;
    let stuck = jobs.releases.find_stuck_releases(0, 0).await.unwrap();
    assert!(
        !stuck.iter().any(|r| r.release_id == claimed_release),
        "a claimed job still owns its release"
    );
}

async fn sibling(jobs: &ReleaseJobs, release: Uuid, mode: &str) -> Uuid {
    let sibling = Uuid::now_v7();
    sqlx::query(
        "INSERT INTO release_states
             (release_id, release_intent_id, project_id, destination_id, artifact_id, status, mode)
         SELECT $2, release_intent_id, project_id, destination_id, artifact_id, 'QUEUED', $3
         FROM release_states WHERE release_id = $1",
    )
    .bind(release)
    .bind(sibling)
    .bind(mode)
    .execute(&jobs.db)
    .await
    .unwrap();
    sibling
}

#[tokio::test]
async fn a_newer_release_cannot_claim_a_target_a_queued_retry_holds() {
    let jobs = retrying().await;
    let (retry, job) = claimed(&jobs).await;
    let newer = sibling(&jobs, retry, "deploy").await;
    expire_now(&jobs, &job).await;

    let claim = jobs
        .offer_and_claim(newer, JobKind::Apply, "embedded:test", "in-process")
        .await
        .unwrap();
    assert_eq!(
        claim, None,
        "the claim itself re-checks, not only the scheduler"
    );
    assert_eq!(status(&jobs, newer).await, "QUEUED");

    let job = claim_again(&jobs, retry).await;
    jobs.complete(&job, Outcome::Succeeded, None).await.unwrap();
    let claim = jobs
        .offer_and_claim(newer, JobKind::Apply, "embedded:test", "in-process")
        .await
        .unwrap();
    assert!(
        claim.is_some(),
        "once the retry ran, the newer release goes"
    );
}

#[tokio::test]
async fn two_queued_retries_for_one_target_are_both_swept() {
    let jobs = retrying().await;
    let (deploy, deploy_job) = claimed(&jobs).await;
    let plan = sibling(&jobs, deploy, "plan").await;
    let plan_job = jobs
        .offer_and_claim(plan, JobKind::Plan, "embedded:test", "in-process")
        .await
        .unwrap()
        .expect("a plan and a deploy for one target run side by side");
    expire_now(&jobs, &deploy_job).await;
    expire_now(&jobs, &plan_job).await;

    let picked = pick_past_concurrent_locks(&jobs, &[deploy, plan]).await;
    assert!(
        picked.contains(&deploy) && picked.contains(&plan),
        "neither retry holds the other"
    );
    retire(&jobs, deploy).await;
    retire(&jobs, plan).await;
}

async fn save_plan_for(jobs: &ReleaseJobs, release: Uuid) {
    sqlx::query(
        "INSERT INTO terraform_plans (release_intent_id, destination_id, work_dir, plan, has_changes)
         SELECT release_intent_id, destination_id, '.', '\\x00', true
         FROM release_states WHERE release_id = $1",
    )
    .bind(release)
    .execute(&jobs.db)
    .await
    .unwrap();
}

async fn has_saved_plan(jobs: &ReleaseJobs, release: Uuid) -> bool {
    sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM terraform_plans tp JOIN release_states rs
                          ON tp.release_intent_id = rs.release_intent_id
                         AND tp.destination_id = rs.destination_id
                        WHERE rs.release_id = $1)",
    )
    .bind(release)
    .fetch_one(&jobs.db)
    .await
    .unwrap()
}

#[tokio::test]
async fn an_attempt_killed_after_it_started_applying_takes_its_saved_plan_with_it() {
    for jobs in [retrying().await, jobs().await] {
        let (release, job) = claimed(&jobs).await;
        save_plan_for(&jobs, release).await;
        jobs.record_apply_started(&job).await.unwrap();
        expire_now(&jobs, &job).await;
        assert!(
            !has_saved_plan(&jobs, release).await,
            "retries {}: nothing may apply that plan again",
            jobs.retries()
        );
        retire(&jobs, release).await;
    }
}

#[tokio::test]
async fn a_holder_interrupted_after_it_started_applying_discards_the_saved_plan() {
    let jobs = retrying().await;
    let (release, job) = claimed(&jobs).await;
    save_plan_for(&jobs, release).await;
    jobs.record_apply_started(&job).await.unwrap();
    jobs.interrupt(&job, InterruptReason::Drained, TofuExit::Killed)
        .await
        .unwrap();
    assert!(!has_saved_plan(&jobs, release).await);
    retire(&jobs, release).await;
}

#[tokio::test]
async fn an_attempt_interrupted_before_it_started_applying_keeps_its_saved_plan() {
    let jobs = retrying().await;
    let (release, job) = claimed(&jobs).await;
    save_plan_for(&jobs, release).await;
    assert!(!jobs.apply_started(&job).await.unwrap());
    expire_now(&jobs, &job).await;
    assert!(has_saved_plan(&jobs, release).await, "the retry applies it");
    retire(&jobs, release).await;
}

#[tokio::test]
async fn a_release_that_ends_failed_drops_its_saved_plan_even_before_apply_started() {
    let jobs = retrying().await;
    let (release, mut job) = claimed(&jobs).await;
    save_plan_for(&jobs, release).await;
    for _ in 1..MAX_ATTEMPTS {
        expire_now(&jobs, &job).await;
        assert!(
            has_saved_plan(&jobs, release).await,
            "a retry still applies it"
        );
        job = claim_again(&jobs, release).await;
    }
    assert!(matches!(
        expire_now(&jobs, &job).await,
        AfterInterrupt::Failed { .. }
    ));
    assert!(!has_saved_plan(&jobs, release).await);

    let (capped, job) = claimed(&jobs).await;
    save_plan_for(&jobs, capped).await;
    jobs.complete(&job, Outcome::Failed, Some("run cap".into()))
        .await
        .unwrap();
    assert!(!has_saved_plan(&jobs, capped).await);
}

async fn end_release(jobs: &ReleaseJobs, release: Uuid, status: &str) {
    sqlx::query(
        "UPDATE release_states SET status = $2, completed_at = now(), updated_at = now()
         WHERE release_id = $1",
    )
    .bind(release)
    .bind(status)
    .execute(&jobs.db)
    .await
    .unwrap();
}

/// An attempt offered while the release was queued, left behind when the
/// release ended without going through the job, as a force release's cancel
/// or the runner webhook does.
async fn offered_on(jobs: &ReleaseJobs, status: &str) -> (Uuid, String) {
    let release = queued_release(jobs).await;
    offer_attempt(jobs, release, 1).await;
    end_release(jobs, release, status).await;
    (release, job_id(release, 1))
}

async fn stream_of(jobs: &ReleaseJobs, id: &str) -> Vec<ReleaseJobEvent> {
    jobs.events
        .read_stream_all(&format!("forest-release-job-{id}"), 0)
        .await
        .unwrap()
        .into_iter()
        .map(|recorded| serde_json::from_value(recorded.data).unwrap())
        .collect()
}

async fn withdrawals(jobs: &ReleaseJobs, id: &str) -> usize {
    stream_of(jobs, id)
        .await
        .iter()
        .filter(|e| matches!(e, ReleaseJobEvent::Withdrawn { .. }))
        .count()
}

async fn state_of(jobs: &ReleaseJobs, id: &str) -> String {
    sqlx::query_scalar("SELECT state FROM release_jobs WHERE id = $1")
        .bind(id)
        .fetch_one(&jobs.db)
        .await
        .unwrap()
}

/// Other tests leave stale jobs behind and each sweep takes the oldest 100,
/// so sweep until this one has gone.
async fn sweep_until_withdrawn(jobs: &ReleaseJobs, id: &str) {
    for _ in 0..100 {
        jobs.withdraw_stale().await.unwrap();
        if state_of(jobs, id).await == "withdrawn" {
            return;
        }
    }
    panic!("{id} was never withdrawn");
}

#[tokio::test]
async fn the_sweep_withdraws_an_offered_job_whose_release_ended() {
    let jobs = jobs().await;
    for status in ["FAILED", "SUCCEEDED", "CANCELLED", "SUPERSEDED", "RUNNING"] {
        let (_, id) = offered_on(&jobs, status).await;
        sweep_until_withdrawn(&jobs, &id).await;
        assert_eq!(withdrawals(&jobs, &id).await, 1, "{status}");
        assert!(
            matches!(
                stream_of(&jobs, &id).await.last(),
                Some(ReleaseJobEvent::Withdrawn { release_status, .. }) if release_status == status
            ),
            "{status}"
        );
    }
}

#[tokio::test]
async fn the_sweep_leaves_an_offered_job_on_a_queued_release_alone() {
    let jobs = jobs().await;
    let release = queued_release(&jobs).await;
    offer_attempt(&jobs, release, 1).await;
    let id = job_id(release, 1);
    assert!(
        !jobs
            .withdraw_stale()
            .await
            .unwrap()
            .iter()
            .any(|w| w.job_id == id)
    );
    assert_eq!(jobs.withdraw(&id).await.unwrap(), None);
    assert_eq!(state_of(&jobs, &id).await, "offered");
    assert_eq!(withdrawals(&jobs, &id).await, 0);

    retire(&jobs, release).await;
    sweep_until_withdrawn(&jobs, &id).await;
}

#[tokio::test]
async fn two_concurrent_sweeps_withdraw_a_job_once() {
    let jobs = jobs().await;
    for _ in 0..10 {
        let (_, id) = offered_on(&jobs, "FAILED").await;
        let (a, b) = tokio::join!(jobs.withdraw(&id), jobs.withdraw(&id));
        let (a, b) = (a.unwrap(), b.unwrap());
        assert!(a.is_none() || b.is_none(), "{a:?} / {b:?}");
        sweep_until_withdrawn(&jobs, &id).await;
        assert_eq!(withdrawals(&jobs, &id).await, 1);
    }
}

// Global sweeps in neighbouring tests must not withdraw the offer before the claim exercises it.
#[sqlx::test(migrations = "./migrations")]
async fn an_offered_job_on_a_release_that_left_the_queue_is_never_claimed(db: PgPool) {
    EventStore::new(db.clone()).migrate().await.unwrap();
    let jobs = jobs_in(db).await;
    for ended in ["FAILED", "SUCCEEDED", "CANCELLED"] {
        let (release, id) = offered_on(&jobs, ended).await;
        let release_events = release_event_count(&jobs, release).await;

        let claim = jobs
            .offer_and_claim(release, JobKind::Apply, "embedded:test", "in-process")
            .await
            .unwrap();

        assert_eq!(claim, None, "{ended}");
        assert_eq!(state_of(&jobs, &id).await, "offered", "{ended}");
        assert_eq!(status(&jobs, release).await, ended);
        assert_eq!(release_event_count(&jobs, release).await, release_events);
        assert_eq!(claimed_jobs(&jobs, release).await, 0, "{ended}");
        for attempt in 1..=2 {
            assert!(
                !stream_of(&jobs, &job_id(release, attempt))
                    .await
                    .iter()
                    .any(|e| matches!(e, ReleaseJobEvent::Claimed { .. })),
                "{ended}: a claim was written"
            );
        }
    }
}

async fn release_event_count(jobs: &ReleaseJobs, release: Uuid) -> i64 {
    sqlx::query_scalar("SELECT count(*) FROM release_events WHERE release_id = $1")
        .bind(release)
        .fetch_one(&jobs.db)
        .await
        .unwrap()
}

async fn claimed_jobs(jobs: &ReleaseJobs, release: Uuid) -> i64 {
    sqlx::query_scalar(
        "SELECT count(*) FROM release_jobs WHERE release_state_id = $1 AND state = 'claimed'",
    )
    .bind(release)
    .fetch_one(&jobs.db)
    .await
    .unwrap()
}

#[tokio::test]
async fn a_sweep_racing_a_claim_on_an_ended_release_withdraws_and_claims_nothing() {
    let jobs = jobs().await;
    for _ in 0..50 {
        let (release, id) = offered_on(&jobs, "CANCELLED").await;
        let (withdrawn, claim) = tokio::join!(
            jobs.withdraw(&id),
            jobs.offer_and_claim(release, JobKind::Apply, "embedded:test", "in-process"),
        );
        if let Err(e) = &withdrawn {
            assert!(!is_deadlock(e), "{e:?}");
        }
        withdrawn.unwrap();
        assert_eq!(claim.unwrap(), None);
        assert_eq!(claimed_jobs(&jobs, release).await, 0);
        sweep_until_withdrawn(&jobs, &id).await;
        assert_eq!(withdrawals(&jobs, &id).await, 1);
    }
}

#[tokio::test]
async fn a_sweep_racing_a_claim_on_a_queued_release_leaves_the_claim_alone() {
    let jobs = jobs().await;
    for _ in 0..50 {
        let release = queued_release(&jobs).await;
        offer_attempt(&jobs, release, 1).await;
        let id = job_id(release, 1);
        let (withdrawn, claim) = tokio::join!(
            jobs.withdraw(&id),
            jobs.offer_and_claim(release, JobKind::Apply, "embedded:test", "in-process"),
        );
        assert_eq!(withdrawn.unwrap(), None);
        let claim = claim.unwrap().expect("claimed");
        assert_eq!(claim.job_id, id);
        assert_eq!(state_of(&jobs, &id).await, "claimed");
        assert_eq!(status(&jobs, release).await, "RUNNING");
        assert_eq!(withdrawals(&jobs, &id).await, 0);
        jobs.complete(&claim, Outcome::Succeeded, None)
            .await
            .unwrap();
    }
}

#[tokio::test]
async fn replaying_a_withdrawal_leaves_the_job_withdrawn() {
    let jobs = jobs().await;
    let (_, id) = offered_on(&jobs, "FAILED").await;
    sweep_until_withdrawn(&jobs, &id).await;

    let mut conn = jobs.db.acquire().await.unwrap();
    let recorded = jobs
        .events
        .read_stream_all(&format!("forest-release-job-{id}"), 0)
        .await
        .unwrap();
    for _ in 0..2 {
        for event in &recorded {
            let data: ReleaseJobEvent = serde_json::from_value(event.data.clone()).unwrap();
            apply_release_job(&id, event.stream_version, &data, &mut conn)
                .await
                .unwrap();
        }
    }
    assert_eq!(state_of(&jobs, &id).await, "withdrawn");
    let version: i64 = sqlx::query_scalar("SELECT stream_version FROM release_jobs WHERE id = $1")
        .bind(&id)
        .fetch_one(&jobs.db)
        .await
        .unwrap();
    assert_eq!(version, recorded.len() as i64);
}

#[tokio::test]
async fn readers_that_predate_withdrawal_ignore_a_withdrawn_job() {
    let jobs = jobs().await;
    let (release, id) = offered_on(&jobs, "RUNNING").await;
    sweep_until_withdrawn(&jobs, &id).await;
    assert_eq!(jobs.retry_attempt(release).await.unwrap(), None);

    let newer = sibling(&jobs, release, "deploy").await;
    end_release(&jobs, release, "SUCCEEDED").await;
    assert!(!jobs.retry_holds_target(newer).await.unwrap());
    let claim = jobs
        .offer_and_claim(newer, JobKind::Apply, "embedded:test", "in-process")
        .await
        .unwrap()
        .expect("a withdrawn job holds no target");
    jobs.complete(&claim, Outcome::Succeeded, None)
        .await
        .unwrap();
}
