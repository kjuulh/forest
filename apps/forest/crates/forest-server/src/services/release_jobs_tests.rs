use std::sync::atomic::{AtomicUsize, Ordering};

use super::*;
use crate::release_drain::INTERRUPT_GRACE;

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
    let nats_url = std::env::var("NATS_URL").unwrap_or_else(|_| "nats://127.0.0.1:4222".into());
    let nats = async_nats::connect(nats_url).await.expect("nats");
    ReleaseJobs::new(
        db.clone(),
        EventStore::new(db.clone()),
        ReleaseEventStore { db, nats },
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
        "INSERT INTO release_states
             (release_id, release_intent_id, project_id, destination_id, artifact_id, status)
         VALUES ($1, $2, $3, $4, $5, 'QUEUED')",
    )
    .bind(release)
    .bind(intent)
    .bind(project)
    .bind(Uuid::now_v7())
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
    assert_eq!(jobs.expire(&job).await.unwrap(), Some(release));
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
    offer_attempt(&jobs, release, 2).await;
    requeue(&jobs, release).await;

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
    offer_attempt(&jobs, release, 2).await;
    requeue(&jobs, release).await;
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
