//! Each test interrupts a step as production does, by draining the replica
//! that holds it or letting its lease run out, and a second replica takes the
//! retry. The scripted destination records `ApplyStarted` where terraform
//! would.

use std::{
    collections::HashMap,
    sync::{Arc, Mutex},
    time::Duration,
};

use forest_models::Destination;
use forest_server::destination_services::{DestinationServices, DestinationServicesState};
use forest_server::destinations::logger::DestinationLogger;
use forest_server::destinations::{DestinationEdge, DestinationIndex, DestinationService};
use forest_server::domains::release_job::{MAX_ATTEMPTS, parse_job_id};
use forest_server::release_drain::{ReleaseDrain, ensure_not_interrupted, interrupt_signal};
use forest_server::runner_manager::RunnerManager;
use forest_server::scheduler::{INTERRUPTED_AFTER_APPLY_STARTED, Scheduler};
use forest_server::services::plan_guard;
use forest_server::services::release_event_store::ReleaseEventStoreState;
use forest_server::services::release_jobs::{
    self, AfterInterrupt, EXPIRY_GRACE, HEARTBEAT_EVERY, HEARTBEAT_TIMEOUT, JobScope,
    ReleaseJobsMode, ReleaseJobsState,
};
use forest_server::services::release_logs_registry::ReleaseLogsRegistryState;
use forest_server::services::release_registry::ReleaseItem;
use uuid::Uuid;

use super::release_drain::Queued;

#[derive(Debug, Clone, Copy)]
enum Step {
    /// Runs until its replica interrupts it, then exits as terraform does on
    /// SIGINT.
    UntilInterrupted,
    /// Records `ApplyStarted`, then runs until interrupted.
    ApplyUntilInterrupted,
    /// Records `ApplyStarted` (the change lands), then ignores SIGINT until
    /// the drain abandons and kills it.
    ApplyAndIgnoreInterrupt,
    /// Records `ApplyStarted` and succeeds, but only after its replica lost
    /// the lease, so it can report nothing.
    ApplyAndOutliveTheLease,
    Succeed,
    Fail(&'static str),
}

#[derive(Clone)]
struct Scripted {
    type_name: &'static str,
    steps: Arc<HashMap<i32, Step>>,
    remaining: usize,
    calls: Arc<Mutex<Vec<String>>>,
    db: sqlx::PgPool,
}

impl Scripted {
    fn attempt(&self, call: &str) -> i32 {
        let job = release_jobs::current().expect("release steps run as jobs");
        let (_, attempt) = parse_job_id(&job.job.job_id).expect("a job id");
        self.calls.lock().unwrap().push(format!("{call}@{attempt}"));
        attempt
    }

    async fn run(&self, attempt: i32) -> anyhow::Result<()> {
        match self.steps.get(&attempt).copied().unwrap_or(Step::Succeed) {
            Step::Succeed => Ok(()),
            Step::Fail(message) => anyhow::bail!("{message}"),
            Step::UntilInterrupted => until_interrupted().await,
            Step::ApplyUntilInterrupted => {
                release_jobs::apply_starting().await?;
                until_interrupted().await
            }
            Step::ApplyAndIgnoreInterrupt => {
                release_jobs::apply_starting().await?;
                std::future::pending().await
            }
            Step::ApplyAndOutliveTheLease => {
                release_jobs::apply_starting().await?;
                let job = release_jobs::current().expect("a job").job;
                sqlx::query(
                    "UPDATE release_jobs
                        SET leased_until = now() - make_interval(secs => $2)
                      WHERE id = $1",
                )
                .bind(&job.job_id)
                .bind(EXPIRY_GRACE.as_secs_f64() + 5.0)
                .execute(&self.db)
                .await?;
                tokio::time::sleep(HEARTBEAT_EVERY + HEARTBEAT_TIMEOUT + Duration::from_secs(1))
                    .await;
                Ok(())
            }
        }
    }
}

async fn until_interrupted() -> anyhow::Result<()> {
    interrupt_signal()
        .expect("release steps run with an interrupt signal")
        .cancelled()
        .await;
    ensure_not_interrupted()?;
    unreachable!("the step was interrupted")
}

#[async_trait::async_trait]
impl DestinationEdge for Scripted {
    fn name(&self) -> DestinationIndex {
        DestinationIndex {
            organisation: "forest".into(),
            name: self.type_name.into(),
            version: 1,
        }
    }

    async fn release(
        &self,
        _logger: &DestinationLogger,
        _release: &ReleaseItem,
        _destination: &Destination,
    ) -> anyhow::Result<()> {
        let attempt = self.attempt("release");
        self.run(attempt).await
    }

    async fn plan(
        &self,
        _logger: &DestinationLogger,
        _release: &ReleaseItem,
        _destination: &Destination,
    ) -> anyhow::Result<Option<String>> {
        let attempt = self.attempt("plan");
        self.run(attempt).await?;
        Ok(Some(format!("plan from attempt {attempt}")))
    }

    fn supports_plan(&self) -> bool {
        true
    }

    async fn remaining_changes(
        &self,
        _logger: &DestinationLogger,
        _release: &ReleaseItem,
        _destination: &Destination,
    ) -> anyhow::Result<Option<usize>> {
        let attempt = self.attempt("replan");
        self.run(attempt).await?;
        Ok(Some(self.remaining))
    }
}

/// Each of these thirteen tests runs for seconds and keeps its pooled
/// connections throughout. All at once, beside the rest of the suite on a
/// many-core machine, they exceeded the test Postgres's 100 connections and
/// failed unrelated tests at random. One `Retried` per test: a second would
/// wait on a permit its own test holds.
static SLOTS: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(4);

struct Retried {
    queued: Queued,
    destinations: DestinationServices,
    calls: Arc<Mutex<Vec<String>>>,
    _slot: tokio::sync::SemaphorePermit<'static>,
}

impl Retried {
    async fn new(steps: &[(i32, Step)], remaining: usize) -> anyhow::Result<Self> {
        Self::with_mode(steps, remaining, "deploy").await
    }

    async fn with_mode(
        steps: &[(i32, Step)],
        remaining: usize,
        mode: &str,
    ) -> anyhow::Result<Self> {
        Self::build(steps, remaining, mode, "generic").await
    }

    /// A terraform destination, the only type the plan guard applies to.
    async fn terraform_plan(steps: &[(i32, Step)]) -> anyhow::Result<Self> {
        Self::build(steps, 0, "plan", "terraform").await
    }

    async fn build(
        steps: &[(i32, Step)],
        remaining: usize,
        mode: &str,
        type_name: &'static str,
    ) -> anyhow::Result<Self> {
        let slot = SLOTS.acquire().await.expect("never closed");
        let queued = Queued::with_mode("finish", mode).await?;
        sqlx::query(
            "UPDATE destinations SET type_name = $2
             WHERE id = (SELECT destination_id FROM release_states WHERE release_id = $1)",
        )
        .bind(queued.release_id)
        .bind(type_name)
        .execute(&queued.fixture.db)
        .await?;
        let calls = Arc::new(Mutex::new(Vec::new()));
        let state = &queued.fixture.state;
        let scripted = Scripted {
            type_name,
            steps: Arc::new(steps.iter().copied().collect()),
            remaining,
            calls: calls.clone(),
            db: queued.fixture.db.clone(),
        };
        let destinations = state
            .destination_services()
            .with_destination(DestinationService::new(
                scripted,
                state.release_logs_registry(),
            ));
        Ok(Self {
            queued,
            destinations,
            calls,
            _slot: slot,
        })
    }

    fn release_id(&self) -> Uuid {
        self.queued.release_id
    }

    fn replica(&self) -> Scheduler {
        Scheduler::new(
            &self.queued.fixture.state,
            RunnerManager::new(),
            false,
            ReleaseDrain::with_graces(
                Duration::from_secs(1),
                Duration::from_secs(1),
                Duration::from_secs(1),
            ),
        )
        .with_release_jobs(ReleaseJobsMode::On, Duration::from_secs(600))
        .with_destinations(self.destinations.clone())
    }

    /// The first replica claims the release and starts its step. From then
    /// on a soak policy holds the target: a retry skips soak, but the test
    /// server's own scheduler (jobs off) would otherwise take the requeued
    /// release.
    async fn first_attempt(&mut self) -> anyhow::Result<Scheduler> {
        let replica = self.replica();
        replica.dispatch(self.release_id());
        self.queued.let_the_claim_through().await?;
        self.queued.wait_until_running().await;

        let (environment, project) = (self.environment().await, self.project_id().await);
        sqlx::query(
            "INSERT INTO policies (project_id, name, policy_type, config)
             VALUES ($1, $2, 'soak_time', $3)",
        )
        .bind(project)
        .bind(format!("soak-{environment}"))
        .bind(serde_json::json!({
            "source_environment": "not-yet-deployed",
            "target_environment": environment,
            "duration_seconds": 3600,
        }))
        .execute(&self.queued.fixture.db)
        .await?;
        Ok(replica)
    }

    /// Another replica takes the release's next attempt and starts it.
    async fn next_attempt(&self) -> Scheduler {
        let replica = self.replica();
        replica.dispatch(self.release_id());
        replica
    }

    async fn calls(&self) -> Vec<String> {
        self.calls.lock().unwrap().clone()
    }

    async fn wait_for_calls(&self, n: usize) {
        for _ in 0..200 {
            if self.calls().await.len() >= n {
                return;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        panic!("the step never ran: {:?}", self.calls().await);
    }

    async fn status(&self) -> (String, Option<String>) {
        self.queued.status().await
    }

    async fn wait_until_ended(&self) -> (String, Option<String>) {
        for _ in 0..400 {
            let status = self.status().await;
            if matches!(status.0.as_str(), "SUCCEEDED" | "FAILED" | "CANCELLED") {
                return status;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        panic!("the release never ended: {:?}", self.status().await);
    }

    async fn jobs(&self) -> Vec<(i32, String)> {
        sqlx::query_as(
            "SELECT attempt, state FROM release_jobs WHERE release_state_id = $1 ORDER BY attempt",
        )
        .bind(self.release_id())
        .fetch_all(&self.queued.fixture.db)
        .await
        .expect("jobs")
    }

    async fn requeues(&self) -> Vec<String> {
        self.queued
            .fixture
            .state
            .release_event_store()
            .requeues(&[self.release_id()])
            .await
            .expect("requeues")
            .remove(&self.release_id())
            .unwrap_or_default()
    }

    async fn intent_status(&self) -> String {
        sqlx::query_scalar(
            "SELECT i.status FROM release_intents i
             JOIN release_states rs ON rs.release_intent_id = i.id
             WHERE rs.release_id = $1",
        )
        .bind(self.release_id())
        .fetch_one(&self.queued.fixture.db)
        .await
        .expect("intent")
    }

    async fn wait_for_intent_to_end(&self) -> String {
        for _ in 0..200 {
            let status = self.intent_status().await;
            if status != "ACTIVE" {
                return status;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        panic!(
            "the intent never ended (its finaliser logs and swallows errors: look for \
             'failed to finalize direct intent')"
        );
    }

    async fn environment(&self) -> String {
        sqlx::query_scalar(
            "SELECT d.environment FROM destinations d
             JOIN release_states rs ON rs.destination_id = d.id
             WHERE rs.release_id = $1",
        )
        .bind(self.release_id())
        .fetch_one(&self.queued.fixture.db)
        .await
        .expect("environment")
    }

    async fn destination_id(&self) -> Uuid {
        sqlx::query_scalar("SELECT destination_id FROM release_states WHERE release_id = $1")
            .bind(self.release_id())
            .fetch_one(&self.queued.fixture.db)
            .await
            .expect("destination")
    }

    async fn plan_holder(&self, plan_stage: serde_json::Value) -> Uuid {
        let db = &self.queued.fixture.db;
        let (environment, project, destination) = (
            self.environment().await,
            self.project_id().await,
            self.destination_id().await,
        );
        let intent = Uuid::now_v7();
        sqlx::query(
            "INSERT INTO release_intents
                 (id, artifact, annotation_id, project_id, status, stages, stage_states)
             VALUES ($1, $2, $3, $4, 'ACTIVE', $5, $6)",
        )
        .bind(intent)
        .bind(Uuid::now_v7())
        .bind(Uuid::now_v7())
        .bind(project)
        .bind(serde_json::json!({
            "plan-prod": { "type": "plan", "environment": environment, "depends_on": [] },
            "deploy-prod": {
                "type": "deploy", "environment": environment, "depends_on": ["plan-prod"]
            }
        }))
        .bind(serde_json::json!({
            "plan-prod": plan_stage,
            "deploy-prod": { "status": "PENDING" }
        }))
        .execute(db)
        .await
        .expect("holder intent");
        sqlx::query(
            "INSERT INTO release_states
                 (release_id, release_intent_id, project_id, destination_id, artifact_id,
                  status, stage_id, mode, queued_at)
             VALUES ($1, $2, $3, $4, $5, 'SUCCEEDED', 'plan-prod', 'plan',
                     now() - interval '1 hour')",
        )
        .bind(Uuid::now_v7())
        .bind(intent)
        .bind(project)
        .bind(destination)
        .bind(Uuid::now_v7())
        .execute(db)
        .await
        .expect("holder plan release");
        sqlx::query(
            "INSERT INTO terraform_plans
                 (release_intent_id, destination_id, work_dir, plan, has_changes)
             VALUES ($1, $2, '.', '\\x00', true)",
        )
        .bind(intent)
        .bind(destination)
        .execute(db)
        .await
        .expect("holder saved plan");
        intent
    }

    async fn plan_guard_decision(&self) -> String {
        let db = &self.queued.fixture.db;
        let state = self
            .queued
            .fixture
            .state
            .release_event_store()
            .get_release_state(&self.release_id())
            .await
            .expect("release state");
        let own = plan_guard::WaitingPlan {
            intent_id: state.release_intent_id,
            project_id: state.project_id,
            release_id: state.release_id,
            queued_at: state.queued_at,
        };
        let candidates = plan_guard::load_candidates(db, &own, state.destination_id, false)
            .await
            .expect("candidates");
        match plan_guard::decide(&own, &candidates) {
            plan_guard::Decision::Wait(..) => "wait".into(),
            plan_guard::Decision::Proceed { retire } if retire.is_empty() => "proceed".into(),
            plan_guard::Decision::Proceed { .. } => "retire".into(),
        }
    }

    async fn holder_untouched(&self, holder: Uuid) -> (bool, serde_json::Value) {
        let db = &self.queued.fixture.db;
        let saved: bool = sqlx::query_scalar(
            "SELECT EXISTS (SELECT 1 FROM terraform_plans WHERE release_intent_id = $1)",
        )
        .bind(holder)
        .fetch_one(db)
        .await
        .expect("saved plan");
        let stage: serde_json::Value = sqlx::query_scalar(
            "SELECT stage_states->'plan-prod' FROM release_intents WHERE id = $1",
        )
        .bind(holder)
        .fetch_one(db)
        .await
        .expect("holder stage");
        (saved, stage)
    }

    async fn project_id(&self) -> Uuid {
        sqlx::query_scalar("SELECT project_id FROM release_states WHERE release_id = $1")
            .bind(self.release_id())
            .fetch_one(&self.queued.fixture.db)
            .await
            .expect("project")
    }
}

/// Drains the replica: past its window its step is interrupted, and it
/// reports that before it stops.
async fn shut_down(replica: Scheduler) {
    replica.drain().drain().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_plan_interrupted_by_a_shutdown_is_planned_again_on_another_replica() -> anyhow::Result<()>
{
    let mut r = Retried::with_mode(&[(1, Step::UntilInterrupted)], 0, "plan").await?;

    shut_down(r.first_attempt().await?).await;
    assert_eq!(r.status().await, ("QUEUED".into(), None));
    assert_eq!(
        r.jobs().await,
        vec![(1, "interrupted".into()), (2, "offered".into())]
    );

    let _second = r.next_attempt().await;
    assert_eq!(r.wait_until_ended().await, ("SUCCEEDED".into(), None));
    assert_eq!(r.calls().await, vec!["plan@1", "plan@2"]);
    let output: Option<String> =
        sqlx::query_scalar("SELECT plan_output FROM release_states WHERE release_id = $1")
            .bind(r.release_id())
            .fetch_one(&r.queued.fixture.db)
            .await?;
    assert_eq!(output.as_deref(), Some("plan from attempt 2"));
    let requeues = r.requeues().await;
    assert_eq!(requeues.len(), 1);
    assert!(
        requeues[0].contains("shut down") && requeues[0].contains("graceful"),
        "{requeues:?}"
    );

    r.queued.cleanup().await;
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn an_apply_interrupted_before_it_started_runs_again_past_a_soak_policy() -> anyhow::Result<()>
{
    let mut r = Retried::new(&[(1, Step::UntilInterrupted)], 0).await?;

    shut_down(r.first_attempt().await?).await;
    tokio::time::sleep(Duration::from_secs(6)).await;
    assert_eq!(
        r.status().await.0,
        "QUEUED",
        "the soak policy defers the release for a scheduler that does not treat it as a retry"
    );
    let _second = r.next_attempt().await;
    assert_eq!(r.wait_until_ended().await, ("SUCCEEDED".into(), None));
    assert_eq!(
        r.calls().await,
        vec!["release@1", "release@2"],
        "apply never started, so the step (and its saved plan) runs again"
    );

    r.queued.cleanup().await;
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn an_apply_interrupted_after_it_started_and_landed_re_plans_to_empty_and_succeeds()
-> anyhow::Result<()> {
    let mut r = Retried::new(&[(1, Step::ApplyUntilInterrupted)], 0).await?;

    shut_down(r.first_attempt().await?).await;
    let _second = r.next_attempt().await;
    assert_eq!(r.wait_until_ended().await, ("SUCCEEDED".into(), None));
    assert_eq!(
        r.calls().await,
        vec!["release@1", "replan@2"],
        "after ApplyStarted the retry only re-plans"
    );

    r.queued.cleanup().await;
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn an_apply_interrupted_after_it_started_with_changes_left_fails_for_review()
-> anyhow::Result<()> {
    let mut r = Retried::new(&[(1, Step::ApplyUntilInterrupted)], 2).await?;

    shut_down(r.first_attempt().await?).await;
    let _second = r.next_attempt().await;
    let (status, error) = r.wait_until_ended().await;
    assert_eq!(status, "FAILED");
    let error = error.unwrap_or_default();
    assert!(
        error.contains(INTERRUPTED_AFTER_APPLY_STARTED) && error.contains("2 changes left"),
        "{error}"
    );
    assert_eq!(r.calls().await, vec!["release@1", "replan@2"]);

    r.queued.cleanup().await;
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn the_attempt_cap_fails_the_release_only_at_the_cap() -> anyhow::Result<()> {
    let steps: Vec<(i32, Step)> = (1..=MAX_ATTEMPTS)
        .map(|attempt| (attempt, Step::UntilInterrupted))
        .collect();
    let mut r = Retried::new(&steps, 0).await?;

    let mut replica = r.first_attempt().await?;
    for attempt in 1..MAX_ATTEMPTS {
        shut_down(replica).await;
        assert_eq!(
            r.status().await,
            ("QUEUED".into(), None),
            "attempt {attempt} interrupted: the release waits for its retry"
        );
        assert_eq!(r.intent_status().await, "ACTIVE", "nothing downstream ends");
        replica = r.next_attempt().await;
        r.wait_for_calls(attempt as usize + 1).await;
        assert_eq!(r.status().await.0, "RUNNING");
    }
    shut_down(replica).await;

    let (status, error) = r.status().await;
    assert_eq!(status, "FAILED");
    let error = error.unwrap_or_default();
    assert!(
        error.starts_with(&format!(
            "interrupted {MAX_ATTEMPTS} times; last: apply step: "
        )),
        "{error}"
    );
    assert_eq!(
        r.wait_for_intent_to_end().await,
        "FAILED",
        "the failure ends the release"
    );
    assert_eq!(r.requeues().await.len(), MAX_ATTEMPTS as usize - 1);

    r.queued.cleanup().await;
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn a_step_failure_that_says_interrupted_fails_and_is_not_retried() -> anyhow::Result<()> {
    let mut r = Retried::new(
        &[(
            1,
            Step::Fail("Error: operation interrupted by the provider"),
        )],
        0,
    )
    .await?;

    let first = r.replica();
    first.dispatch(r.release_id());
    r.queued.let_the_claim_through().await?;
    let (status, error) = r.wait_until_ended().await;
    assert_eq!(status, "FAILED");
    assert!(
        error
            .unwrap_or_default()
            .contains("interrupted by the provider")
    );
    assert_eq!(r.jobs().await, vec![(1, "failed".into())]);
    assert!(r.requeues().await.is_empty());

    r.queued.cleanup().await;
    Ok(())
}

/// The triage case: an ECS service update was applied, and the replica
/// holding it was killed before it could report. The retry re-plans, finds
/// nothing left and succeeds, so nothing downstream is cancelled.
#[tokio::test(flavor = "multi_thread")]
async fn an_ecs_service_update_killed_after_it_landed_is_retried_to_success() -> anyhow::Result<()>
{
    let mut r = Retried::new(&[(1, Step::ApplyAndIgnoreInterrupt)], 0).await?;

    shut_down(r.first_attempt().await?).await;
    let requeues = r.requeues().await;
    assert!(requeues[0].contains("killed"), "{requeues:?}");

    let _second = r.next_attempt().await;
    assert_eq!(r.wait_until_ended().await, ("SUCCEEDED".into(), None));
    assert_eq!(r.calls().await, vec!["release@1", "replan@2"]);
    assert_eq!(r.wait_for_intent_to_end().await, "SUCCEEDED");

    r.queued.cleanup().await;
    Ok(())
}

/// PR 2 review N8: the apply succeeded, but the holder had lost its lease,
/// so it could not report. The watchdog interrupts the job, and the retry
/// re-plans to empty.
#[tokio::test(flavor = "multi_thread")]
async fn a_lease_lost_after_a_successful_apply_re_plans_to_empty_and_succeeds() -> anyhow::Result<()>
{
    let mut r = Retried::new(&[(1, Step::ApplyAndOutliveTheLease)], 0).await?;

    let first = r.first_attempt().await?;
    for _ in 0..400 {
        if first.drain().in_flight() == 0 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert_eq!(
        r.status().await.0,
        "RUNNING",
        "a holder without its lease reports nothing"
    );

    let jobs = r.queued.fixture.state.release_jobs().with_retries(true);
    let (job_id, fence): (String, i64) =
        sqlx::query_as("SELECT id, fence FROM release_jobs WHERE release_state_id = $1")
            .bind(r.release_id())
            .fetch_one(&r.queued.fixture.db)
            .await?;
    let mine = jobs
        .expire(&JobScope { job_id, fence })
        .await?
        .expect("the watchdog expires the job");
    assert_eq!(mine.after, AfterInterrupt::Requeued { attempt: 2 });

    let _second = r.next_attempt().await;
    assert_eq!(r.wait_until_ended().await, ("SUCCEEDED".into(), None));
    assert_eq!(r.calls().await, vec!["release@1", "replan@2"]);

    r.queued.cleanup().await;
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn a_retry_is_not_superseded_and_holds_its_target() -> anyhow::Result<()> {
    let mut r = Retried::new(&[(1, Step::UntilInterrupted)], 0).await?;
    shut_down(r.first_attempt().await?).await;

    let (environment, project) = (r.environment().await, r.project_id().await);
    let db = &r.queued.fixture.db;
    sqlx::query(
        "INSERT INTO policies (project_id, name, policy_type, config)
         VALUES ($1, $2, 'supersede_pending', $3)",
    )
    .bind(project)
    .bind(format!("collapse-{environment}"))
    .bind(serde_json::json!({
        "target_environment": environment,
        "same_branch_only": false,
        "cancel_in_progress": false,
    }))
    .execute(db)
    .await?;
    let newer = Uuid::now_v7();
    sqlx::query(
        "INSERT INTO release_states
             (release_id, release_intent_id, project_id, destination_id, artifact_id, status)
         SELECT $2, release_intent_id, project_id, destination_id, artifact_id, 'QUEUED'
         FROM release_states WHERE release_id = $1",
    )
    .bind(r.release_id())
    .bind(newer)
    .execute(db)
    .await?;

    let replica = r.replica();
    replica.dispatch(newer);
    tokio::time::sleep(Duration::from_millis(500)).await;
    let newer_status: String =
        sqlx::query_scalar("SELECT status FROM release_states WHERE release_id = $1")
            .bind(newer)
            .fetch_one(db)
            .await?;
    assert_eq!(
        newer_status, "QUEUED",
        "the newer release waits for the retry"
    );
    assert_eq!(r.status().await.0, "QUEUED", "the retry is not superseded");

    replica.dispatch(r.release_id());
    assert_eq!(r.wait_until_ended().await, ("SUCCEEDED".into(), None));

    r.queued.cleanup().await;
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn a_retry_is_still_refused_by_a_policy_deny() -> anyhow::Result<()> {
    let mut r = Retried::new(&[(1, Step::UntilInterrupted)], 0).await?;
    shut_down(r.first_attempt().await?).await;

    let (environment, project) = (r.environment().await, r.project_id().await);
    let db = &r.queued.fixture.db;
    sqlx::query(
        "UPDATE annotations SET ref = jsonb_set(ref, '{commit_branch}', '\"feature/review\"')
         WHERE id = (SELECT i.annotation_id FROM release_intents i
                     JOIN release_states rs ON rs.release_intent_id = i.id
                     WHERE rs.release_id = $1)",
    )
    .bind(r.release_id())
    .execute(db)
    .await?;
    sqlx::query(
        "INSERT INTO policies (project_id, name, policy_type, config)
         VALUES ($1, 'main-only', 'branch_restriction', $2)",
    )
    .bind(project)
    .bind(serde_json::json!({
        "target_environment": environment,
        "branch_pattern": "^main$",
    }))
    .execute(db)
    .await?;

    let _second = r.next_attempt().await;
    let (status, error) = r.wait_until_ended().await;
    assert_eq!(status, "FAILED");
    assert!(
        error
            .unwrap_or_default()
            .contains("blocked by policy 'main-only'"),
        "a retry was admitted already, but a deny is a safety rule"
    );
    assert_eq!(r.calls().await, vec!["release@1"]);

    r.queued.cleanup().await;
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn a_retried_plan_proceeds_past_another_intents_saved_plan_and_leaves_it_alone()
-> anyhow::Result<()> {
    let mut r = Retried::terraform_plan(&[(1, Step::UntilInterrupted)]).await?;
    shut_down(r.first_attempt().await?).await;

    let approved = serde_json::json!({ "status": "SUCCEEDED", "approval_status": "APPROVED" });
    let holder = r.plan_holder(approved.clone()).await;
    assert_eq!(
        r.plan_guard_decision().await,
        "wait",
        "a first attempt would wait for the approved, unapplied plan"
    );

    let _second = r.next_attempt().await;
    assert_eq!(r.wait_until_ended().await, ("SUCCEEDED".into(), None));
    assert_eq!(r.calls().await, vec!["plan@1", "plan@2"]);
    assert_eq!(r.holder_untouched(holder).await, (true, approved));

    r.queued.cleanup().await;
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn a_retried_plan_does_not_retire_an_older_plan_awaiting_approval() -> anyhow::Result<()> {
    let mut r = Retried::terraform_plan(&[(1, Step::UntilInterrupted)]).await?;
    shut_down(r.first_attempt().await?).await;

    let awaiting =
        serde_json::json!({ "status": "ACTIVE", "approval_status": "AWAITING_APPROVAL" });
    let holder = r.plan_holder(awaiting.clone()).await;
    assert_eq!(
        r.plan_guard_decision().await,
        "retire",
        "a first attempt would mark the older plan stale and delete its saved plan"
    );

    let _second = r.next_attempt().await;
    assert_eq!(r.wait_until_ended().await, ("SUCCEEDED".into(), None));
    assert_eq!(r.holder_untouched(holder).await, (true, awaiting));

    r.queued.cleanup().await;
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn an_apply_killed_after_it_started_is_refused_by_a_scheduler_without_retries()
-> anyhow::Result<()> {
    let mut r = Retried::build(
        &[(1, Step::ApplyAndIgnoreInterrupt)],
        0,
        "deploy",
        "terraform",
    )
    .await?;
    let db = r.queued.fixture.db.clone();
    sqlx::query(
        "INSERT INTO release_states
             (release_id, release_intent_id, project_id, destination_id, artifact_id,
              status, mode)
         SELECT $2, release_intent_id, project_id, destination_id, artifact_id,
                'SUCCEEDED', 'plan'
         FROM release_states WHERE release_id = $1",
    )
    .bind(r.release_id())
    .bind(Uuid::now_v7())
    .execute(&db)
    .await?;
    sqlx::query(
        "INSERT INTO terraform_plans (release_intent_id, destination_id, work_dir, plan, has_changes)
         SELECT release_intent_id, destination_id, '.', '\\x00', true
         FROM release_states WHERE release_id = $1",
    )
    .bind(r.release_id())
    .execute(&db)
    .await?;

    let _killed = r.first_attempt().await?;
    r.wait_for_calls(1).await;
    let (job_id, fence): (String, i64) =
        sqlx::query_as("SELECT id, fence FROM release_jobs WHERE release_state_id = $1")
            .bind(r.release_id())
            .fetch_one(&db)
            .await?;
    sqlx::query(
        "UPDATE release_jobs SET leased_until = now() - make_interval(secs => $2) WHERE id = $1",
    )
    .bind(&job_id)
    .bind(EXPIRY_GRACE.as_secs_f64() + 1.0)
    .execute(&db)
    .await?;
    let jobs = r.queued.fixture.state.release_jobs().with_retries(true);
    let expired = jobs
        .expire(&JobScope { job_id, fence })
        .await?
        .expect("expired");
    assert_eq!(expired.after, AfterInterrupt::Requeued { attempt: 2 });
    let saved: bool = sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM terraform_plans tp JOIN release_states rs
                          ON tp.release_intent_id = rs.release_intent_id
                         AND tp.destination_id = rs.destination_id
                        WHERE rs.release_id = $1)",
    )
    .bind(r.release_id())
    .fetch_one(&db)
    .await?;
    assert!(
        !saved,
        "the expiry discards the plan of an apply that had started"
    );

    sqlx::query("DELETE FROM policies WHERE project_id = $1")
        .bind(r.project_id().await)
        .execute(&db)
        .await?;
    let without_retries = Scheduler::new(
        &r.queued.fixture.state,
        RunnerManager::new(),
        false,
        ReleaseDrain::with_graces(
            Duration::from_secs(60),
            Duration::from_secs(1),
            Duration::from_secs(1),
        ),
    );
    without_retries.dispatch(r.release_id());

    let (status, error) = r.wait_until_ended().await;
    assert_eq!(status, "FAILED");
    let error = error.unwrap_or_default();
    assert!(
        error.contains("Refusing to re-plan and apply something nobody approved"),
        "{error}"
    );
    assert_eq!(
        r.calls().await,
        vec!["release@1"],
        "the retry ran on terraform itself, which refused before running anything"
    );

    r.queued.cleanup().await;
    Ok(())
}
