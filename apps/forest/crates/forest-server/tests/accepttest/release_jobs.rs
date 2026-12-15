use std::time::Duration;

use axum::body::{Body, to_bytes};
use base64::Engine as _;
use forest_server::destinations::terraform_locks::job_principal;
use forest_server::destinations::terraformv1::{TerraformStateStoreState, TerraformV1Server};
use forest_server::domains::release_job::JobKind;
use forest_server::release_drain::ReleaseDrain;
use forest_server::runner_manager::RunnerManager;
use forest_server::scheduler::Scheduler;
use forest_server::services::release_jobs::{
    EXPIRY_GRACE, JobScope, LEASE_EXPIRED, ReleaseJobsMode, ReleaseJobsState, SELF_FENCE_AFTER,
};
use http::{Method, Request, StatusCode};
use tower::ServiceExt;
use uuid::Uuid;

use super::fixtures::{Fixture, fixture};
use super::release_drain::Queued;

fn job_scheduler(queued: &Queued, run_cap: Duration) -> Scheduler {
    Scheduler::new(
        &queued.fixture.state,
        RunnerManager::new(),
        false,
        ReleaseDrain::with_graces(
            Duration::from_secs(60),
            Duration::from_secs(1),
            Duration::from_secs(1),
        ),
    )
    .with_release_jobs(ReleaseJobsMode::On, run_cap)
}

async fn job_of(f: &Fixture, release_id: Uuid) -> (JobScope, String) {
    let (id, fence, state): (String, Option<i64>, String) =
        sqlx::query_as("SELECT id, fence, state FROM release_jobs WHERE release_state_id = $1")
            .bind(release_id)
            .fetch_one(&f.db)
            .await
            .expect("the release has a job");
    (
        JobScope {
            job_id: id,
            fence: fence.expect("claimed"),
        },
        state,
    )
}

async fn wait_until_idle(scheduler: &Scheduler, limit: Duration) {
    let deadline = tokio::time::Instant::now() + limit;
    while scheduler.drain().in_flight() > 0 {
        assert!(
            tokio::time::Instant::now() < deadline,
            "the release task never ended"
        );
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

async fn end_lease(f: &Fixture, job: &JobScope, ago: Duration) {
    sqlx::query(
        "UPDATE release_jobs SET leased_until = now() - make_interval(secs => $2) WHERE id = $1",
    )
    .bind(&job.job_id)
    .bind(ago.as_secs_f64())
    .execute(&f.db)
    .await
    .unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn a_job_backed_release_succeeds_and_keeps_the_release_row_old_code_expects()
-> anyhow::Result<()> {
    let mut queued = Queued::new("finish").await?;
    let scheduler = job_scheduler(&queued, Duration::from_secs(600));

    scheduler.dispatch(queued.release_id);
    queued.let_the_claim_through().await?;
    queued.wait_until_running().await;
    wait_until_idle(&scheduler, Duration::from_secs(30)).await;

    assert_eq!(queued.status().await, ("SUCCEEDED".to_string(), None));
    let (_, state) = job_of(&queued.fixture, queued.release_id).await;
    assert_eq!(state, "succeeded");
    let runner_id: Option<String> =
        sqlx::query_scalar("SELECT runner_id FROM release_states WHERE release_id = $1")
            .bind(queued.release_id)
            .fetch_one(&queued.fixture.db)
            .await?;
    assert_eq!(runner_id.as_deref(), Some("in-process"));

    queued.cleanup().await
}

#[tokio::test(flavor = "multi_thread")]
async fn a_job_past_its_run_cap_is_interrupted_and_failed_by_its_own_holder() -> anyhow::Result<()>
{
    let mut queued = Queued::new("hang").await?;
    let scheduler = job_scheduler(&queued, Duration::from_secs(2));

    scheduler.dispatch(queued.release_id);
    queued.let_the_claim_through().await?;
    queued.wait_until_running().await;
    wait_until_idle(&scheduler, Duration::from_secs(30)).await;

    let (status, error) = queued.status().await;
    assert_eq!(status, "FAILED");
    assert!(
        error.as_deref().unwrap_or_default().contains("run cap"),
        "{error:?}"
    );
    let (_, state) = job_of(&queued.fixture, queued.release_id).await;
    assert_eq!(state, "failed");

    queued.cleanup().await
}

#[tokio::test(flavor = "multi_thread")]
async fn a_holder_cut_off_from_its_lease_fences_itself_and_the_watchdog_fails_the_release()
-> anyhow::Result<()> {
    let mut queued = Queued::new("hang").await?;
    let f = queued.fixture.clone();
    let scheduler = job_scheduler(&queued, Duration::from_secs(600));

    scheduler.dispatch(queued.release_id);
    queued.let_the_claim_through().await?;
    queued.wait_until_running().await;
    let (job, _) = job_of(&f, queued.release_id).await;

    let state_id = format!("test.jobs.{}", Uuid::new_v4());
    sqlx::query(
        "INSERT INTO terraform_state_locks (state_id, lock_id, operation, principal, release_id)
         VALUES ($1, 'hung-apply', 'OperationTypeApply', $2, $3)",
    )
    .bind(&state_id)
    .bind(job.principal())
    .bind(queued.release_id)
    .execute(&f.db)
    .await?;

    let mut cut_off = f.db.begin().await?;
    sqlx::query("SELECT 1 FROM release_jobs WHERE id = $1 FOR UPDATE")
        .bind(&job.job_id)
        .execute(&mut *cut_off)
        .await?;

    wait_until_idle(&scheduler, SELF_FENCE_AFTER + Duration::from_secs(20)).await;
    cut_off.rollback().await?;

    assert_eq!(
        queued.status().await.0,
        "RUNNING",
        "a holder that lost its lease reports nothing"
    );
    let jobs = f.state.release_jobs();
    assert!(
        !jobs
            .expire_overdue()
            .await?
            .iter()
            .any(|e| e.release_id == queued.release_id),
        "the lease is not expired before its grace has passed"
    );

    end_lease(&f, &job, EXPIRY_GRACE + Duration::from_secs(1)).await;
    assert!(
        jobs.expire_overdue()
            .await?
            .iter()
            .any(|e| e.release_id == queued.release_id)
    );

    assert_eq!(
        queued.status().await,
        ("FAILED".to_string(), Some(LEASE_EXPIRED.to_string()))
    );
    assert_eq!(job_of(&f, queued.release_id).await.1, "interrupted");
    let lock: Option<String> =
        sqlx::query_scalar("SELECT lock_id FROM terraform_state_locks WHERE state_id = $1")
            .bind(&state_id)
            .fetch_optional(&f.db)
            .await?;
    assert_eq!(lock, None, "the dead fence's lock is released");

    queued.cleanup().await
}

async fn call(
    f: &Fixture,
    method: Method,
    path: String,
    password: &str,
    body: String,
) -> StatusCode {
    let auth = format!(
        "Basic {}",
        base64::engine::general_purpose::STANDARD.encode(format!("forest-terraform-v1:{password}"))
    );
    let response = TerraformV1Server::router(f.state.clone())
        .oneshot(
            Request::builder()
                .method(method)
                .uri(path)
                .header(http::header::CONTENT_TYPE, "application/json")
                .header(http::header::AUTHORIZATION, auth)
                .body(Body::from(body))
                .unwrap(),
        )
        .await
        .unwrap();
    let status = response.status();
    let _ = to_bytes(response.into_body(), 1 << 20).await;
    status
}

fn lock_body(lock_id: &str) -> String {
    serde_json::json!({ "ID": lock_id, "Operation": "OperationTypeApply" }).to_string()
}

async fn claimed_job(f: &Fixture) -> (Uuid, JobScope) {
    let suffix = Uuid::now_v7().simple().to_string();
    let org = format!("jobs-{suffix}");
    sqlx::query("INSERT INTO organisations (id, name) VALUES ($1, $2)")
        .bind(Uuid::now_v7())
        .bind(&org)
        .execute(&f.db)
        .await
        .unwrap();
    let project: Uuid = sqlx::query_scalar(
        "INSERT INTO projects (organisation, project) VALUES ($1, 'p') RETURNING id",
    )
    .bind(&org)
    .fetch_one(&f.db)
    .await
    .unwrap();
    let intent = Uuid::now_v7();
    sqlx::query(
        "INSERT INTO release_intents (id, artifact, annotation_id, project_id, status)
         VALUES ($1, $2, $3, $4, 'ACTIVE')",
    )
    .bind(intent)
    .bind(Uuid::new_v4())
    .bind(Uuid::new_v4())
    .bind(project)
    .execute(&f.db)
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
    .bind(Uuid::new_v4())
    .execute(&f.db)
    .await
    .unwrap();
    let job = f
        .state
        .release_jobs()
        .offer_and_claim(release, JobKind::Apply, "embedded:test", "in-process")
        .await
        .unwrap()
        .expect("claimed");
    (release, job)
}

#[tokio::test(flavor = "multi_thread")]
async fn a_backend_writer_cannot_publish_or_unlock_using_the_intake_lock_id() {
    let f = fixture().await.unwrap();
    let (release, job) = claimed_job(&f).await;
    let store = f.state.terraform_state_store();
    let state_id = format!("test.intake.{release}");
    sqlx::query(
        "INSERT INTO terraform_state_locks(state_id, lock_id, operation, principal, release_id)
                 VALUES($1,'held','native-preview',$2,$3)",
    )
    .bind(&state_id)
    .bind(job.principal())
    .bind(release)
    .execute(&f.db)
    .await
    .unwrap();
    let password = store.job_credential(&state_id, &job);
    let write = call(
        &f,
        Method::POST,
        format!("/{state_id}?ID=held"),
        &password,
        "{}".into(),
    )
    .await;
    assert!(!write.is_success());
    let unlock = call(
        &f,
        Method::POST,
        format!("/{state_id}/unlock"),
        &password,
        lock_body("held"),
    )
    .await;
    assert!(!unlock.is_success());
    assert!(store.get(&state_id).await.unwrap().is_none());
    assert_eq!(
        store
            .current_lock(&state_id)
            .await
            .unwrap()
            .unwrap()
            .lock_id,
        "held"
    );
    end_lease(&f, &job, EXPIRY_GRACE + Duration::from_secs(1)).await;
    f.state
        .release_jobs()
        .expire(&job)
        .await
        .unwrap()
        .expect("expired");
    // Lease expiry is not evidence that the worker's sandbox is gone.
    assert!(store.force_unlock(&state_id).await.is_err());
    let held = store
        .current_lock(&state_id)
        .await
        .unwrap()
        .expect("cleanup pending");
    assert_eq!(held.lock_id, "held");
    assert_eq!(held.principal, Some(job.principal()));
}

#[tokio::test(flavor = "multi_thread")]
async fn the_state_backend_refuses_a_dead_fence_and_serves_the_live_one() {
    let f = fixture().await.unwrap();
    let (_, job) = claimed_job(&f).await;
    let state_id = format!("test.jobs.{}", Uuid::new_v4());
    let other_state = format!("test.jobs.{}", Uuid::new_v4());
    let password = f
        .state
        .terraform_state_store()
        .job_credential(&state_id, &job);

    assert_eq!(
        call(
            &f,
            Method::POST,
            format!("/{state_id}/lock"),
            &password,
            lock_body("live")
        )
        .await,
        StatusCode::OK
    );
    assert_eq!(
        call(
            &f,
            Method::POST,
            format!("/{state_id}?ID=live"),
            &password,
            "{}".into()
        )
        .await,
        StatusCode::OK
    );
    let principal: Option<String> =
        sqlx::query_scalar("SELECT principal FROM terraform_state_locks WHERE state_id = $1")
            .bind(&state_id)
            .fetch_one(&f.db)
            .await
            .unwrap();
    assert_eq!(principal, Some(job_principal(&job.job_id, job.fence)));

    end_lease(&f, &job, EXPIRY_GRACE + Duration::from_secs(1)).await;
    f.state
        .release_jobs()
        .expire(&job)
        .await
        .unwrap()
        .expect("expired");

    sqlx::query(
        "INSERT INTO terraform_state_locks (state_id, lock_id, principal) VALUES ($1, 'live', $2)",
    )
    .bind(&state_id)
    .bind(job.principal())
    .execute(&f.db)
    .await
    .unwrap();
    assert_eq!(
        call(
            &f,
            Method::POST,
            format!("/{state_id}?ID=live"),
            &password,
            "{}".into()
        )
        .await,
        StatusCode::CONFLICT,
        "a write after expiry is refused"
    );
    assert_eq!(
        call(
            &f,
            Method::POST,
            format!("/{state_id}/unlock"),
            &password,
            lock_body("live")
        )
        .await,
        StatusCode::CONFLICT
    );
    let other_password = f
        .state
        .terraform_state_store()
        .job_credential(&other_state, &job);
    assert_eq!(
        call(
            &f,
            Method::POST,
            format!("/{other_state}/lock"),
            &other_password,
            lock_body("late")
        )
        .await,
        StatusCode::LOCKED
    );
    let versions: i64 =
        sqlx::query_scalar("SELECT count(*) FROM terraform_states WHERE state_id = $1")
            .bind(&state_id)
            .fetch_one(&f.db)
            .await
            .unwrap();
    assert_eq!(
        versions, 1,
        "only the write made while the fence was live landed"
    );
}
