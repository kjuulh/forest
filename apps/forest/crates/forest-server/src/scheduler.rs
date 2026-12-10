use std::{sync::Arc, time::Duration};

use anyhow::Context;
use forest_grpc_interface::{DestinationInfo, ReleaseArtifactStore, ReleaseMode, WorkAssignment};
use forest_models::ReleaseStatus;
use futures::StreamExt;
use notmad::{Component, ComponentInfo, MadError};
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

use crate::{
    State,
    destination_services::{DestinationServices, DestinationServicesState},
    destinations::{
        DestinationIndex,
        logger::DestinationLogger,
        terraformv1::{TerraformStateStore, TerraformStateStoreState, report_stale_lock_check},
    },
    domains::release_job::{InterruptReason, JobKind, Outcome},
    release_drain::ReleaseDrain,
    runner_manager::RunnerManager,
    secret_refs,
    secrets::SecretStore,
    services::{
        destination_registry::{DestinationRegistry, DestinationRegistryState},
        notification_registry::{NotificationRegistry, NotificationRegistryState},
        policy::{PolicyRegistry, PolicyRegistryState, PolicyType},
        release_event_store::{
            EventPayload, ReleaseEventStore, ReleaseEventStoreState, ReleaseEventType,
        },
        release_finalizer,
        release_jobs::{
            self, AfterInterrupt, Completion, JobScope, LeaseKeeper, ReleaseJobs, ReleaseJobsMode,
            ReleaseJobsState,
        },
        release_logs_registry::{ReleaseLogsRegistry, ReleaseLogsRegistryState},
        release_registry::{ReleaseItem, ReleaseRegistry, ReleaseRegistryState},
        release_token_registry::{
            ReleaseTokenRegistry, ReleaseTokenRegistryState, ReleaseTokenScope,
        },
    },
};

#[derive(Clone)]
struct SchedulerInner {
    release_registry: ReleaseRegistry,
    release_log_registry: ReleaseLogsRegistry,
    destination_registry: DestinationRegistry,
    notification_registry: NotificationRegistry,
    destinations: DestinationServices,
    runner_manager: RunnerManager,
    release_token_registry: ReleaseTokenRegistry,
    release_event_store: ReleaseEventStore,
    event_store: mire::EventStore,
    policy_registry: PolicyRegistry,
    tf_state: TerraformStateStore,
    secret_store: SecretStore,
    nats: async_nats::Client,
    disable_in_process: bool,
    drain: ReleaseDrain,
    release_jobs: ReleaseJobs,
    release_jobs_mode: ReleaseJobsMode,
    run_cap: Duration,
}

pub struct Scheduler {
    inner: Arc<SchedulerInner>,
    nats: async_nats::Client,
}

impl Scheduler {
    pub fn new(
        state: &State,
        runner_manager: RunnerManager,
        disable_in_process: bool,
        drain: ReleaseDrain,
    ) -> Self {
        Self {
            inner: Arc::new(SchedulerInner {
                release_registry: state.release_registry(),
                release_log_registry: state.release_logs_registry(),
                destinations: state.destination_services(),
                destination_registry: state.destination_registry(),
                notification_registry: state.notification_registry(),
                runner_manager,
                release_token_registry: state.release_token_registry(),
                release_event_store: state.release_event_store(),
                event_store: state.event_store.clone(),
                policy_registry: state.policy_registry(),
                tf_state: state.terraform_state_store(),
                secret_store: state.secret_store.clone(),
                nats: state.nats.clone(),
                disable_in_process,
                drain,
                release_jobs: state.release_jobs(),
                release_jobs_mode: ReleaseJobsMode::Off,
                run_cap: release_jobs::DEFAULT_RUN_CAP,
            }),
            nats: state.nats.clone(),
        }
    }

    pub fn with_release_jobs(mut self, mode: ReleaseJobsMode, run_cap: Duration) -> Self {
        let inner = Arc::get_mut(&mut self.inner).expect("configured before it runs");
        inner.release_jobs = inner
            .release_jobs
            .clone()
            .with_retries(mode == ReleaseJobsMode::On);
        inner.release_jobs_mode = mode;
        inner.run_cap = run_cap;
        self
    }

    pub fn with_destinations(mut self, destinations: DestinationServices) -> Self {
        let inner = Arc::get_mut(&mut self.inner).expect("configured before it runs");
        inner.destinations = destinations;
        self
    }

    pub fn drain(&self) -> &ReleaseDrain {
        &self.inner.drain
    }

    pub fn dispatch(&self, release_id: Uuid) {
        let inner = self.inner.clone();
        self.inner.drain.spawn(async move {
            if let Err(e) = inner.handle_release(release_id).await {
                tracing::warn!(%release_id, "failed to handle release: {e:#}");
            }
        });
    }
}

impl SchedulerInner {
    async fn defer(&self, release_id: Uuid) {
        if let Err(e) = crate::services::newest_wins::move_to_back_of_sweep(
            &self.release_event_store.db,
            release_id,
        )
        .await
        {
            tracing::warn!(%release_id, "could not move the deferred release to the back of the sweep: {e:#}");
        }
    }

    async fn handle_release(&self, release_id: Uuid) -> anyhow::Result<()> {
        if let Err(closed) = self.drain.accepting_work() {
            tracing::info!(%release_id, "{closed} — leaving release queued for another replica");
            return Ok(());
        }
        tracing::debug!(%release_id, "scheduler picked up release");

        let release_state = match self
            .release_event_store
            .get_release_state(&release_id)
            .await
        {
            Ok(s) => s,
            Err(e) => {
                tracing::debug!(%release_id, "release not found or already processed: {e:#}");
                return Ok(());
            }
        };

        if release_state.status != "QUEUED" {
            tracing::debug!(%release_id, status = %release_state.status, "skipping release (not QUEUED)");
            return Ok(());
        }

        tracing::info!(%release_id, project_id = %release_state.project_id, destination_id = %release_state.destination_id, "processing queued release");

        let mut dest = self
            .destination_registry
            .get(&release_state.destination_id)
            .await?
            .context("failed to find a destination")?;

        let retry = match self.release_jobs_mode {
            ReleaseJobsMode::On => self.release_jobs.retry_attempt(release_id).await?,
            ReleaseJobsMode::Off => None,
        };
        if let Some(attempt) = retry {
            tracing::info!(
                %release_id,
                attempt,
                "retrying an interrupted release step: it was admitted already, so supersede, \
                 soak and the plan guard are skipped"
            );
        } else if self.release_jobs_mode == ReleaseJobsMode::On
            && self.release_jobs.retry_holds_target(release_id).await?
        {
            tracing::debug!(
                %release_id,
                "leaving release queued: an interrupted release for the same target retries first"
            );
            return Ok(());
        }

        match if retry.is_some() {
            Ok(crate::services::supersede::Verdict::Proceed)
        } else {
            crate::services::supersede::collapse_queue(
                &self.release_event_store,
                &self.policy_registry,
                &self.nats,
                release_id,
                release_state.project_id,
                release_state.destination_id,
                &dest.environment,
            )
            .await
        } {
            Ok(crate::services::supersede::Verdict::Proceed) => {}
            Ok(crate::services::supersede::Verdict::Superseded) => {
                tracing::info!(
                    %release_id,
                    destination = %dest.name,
                    "release superseded by a newer pending release for the same target"
                );
                return Ok(());
            }
            Ok(crate::services::supersede::Verdict::LeftQueue) => {
                tracing::debug!(
                    %release_id,
                    destination = %dest.name,
                    "release is no longer queued — another scheduler retired or \
                     claimed it while this one was deciding"
                );
                return Ok(());
            }
            Err(e) => {
                tracing::warn!(
                    %release_id,
                    "supersede check failed, dispatching as normal: {e:#}"
                );
            }
        }

        let branch: Option<String> = sqlx::query_scalar(
            "SELECT a.ref->>'commit_branch'
             FROM release_intents i
             JOIN annotations a ON a.id = i.annotation_id
             WHERE i.id = $1",
        )
        .bind(release_state.release_intent_id)
        .fetch_one(&self.release_event_store.db)
        .await
        .context("load the queued release annotation branch")?;

        let evaluations = match self
            .policy_registry
            .evaluate_for_environment(
                &release_state.project_id,
                &dest.environment,
                branch.as_deref(),
                None,
                Some(&release_state.artifact_id),
            )
            .await
        {
            Ok(evaluations) => evaluations,
            Err(e) => {
                tracing::warn!(
                    %release_id,
                    env = %dest.environment,
                    "scheduler: release deferred, policies could not be evaluated: {e:#}"
                );
                self.defer(release_id).await;
                return Ok(());
            }
        };

        if let Some(eval) = evaluations
            .iter()
            .find(|eval| !eval.passed && eval.policy_type == PolicyType::BranchRestriction)
        {
            let reason = format!("blocked by policy '{}': {}", eval.policy_name, eval.reason);
            self.release_event_store
                .emit_event(
                    release_id,
                    ReleaseEventType::Failed,
                    EventPayload {
                        error_message: Some(reason),
                        ..Default::default()
                    },
                    None,
                )
                .await?;
            return Ok(());
        }
        for eval in evaluations.iter().filter(|_| retry.is_none()) {
            if !eval.passed && eval.policy_type == PolicyType::SoakTime {
                tracing::debug!(
                    %release_id,
                    policy = %eval.policy_name,
                    env = %dest.environment,
                    "scheduler: release deferred by soak_time policy — {}",
                    eval.reason,
                );
                self.defer(release_id).await;
                return Ok(());
            }
        }

        if retry.is_none()
            && crate::services::newest_wins::applies_to(
                &dest.destination_type.organisation,
                &dest.destination_type.name,
            )
        {
            let same_branch_only = match self
                .policy_registry
                .supersede_pending_for_environment(&release_state.project_id, &dest.environment)
                .await
            {
                Ok(policy) => policy.is_some_and(|(_, config)| config.same_branch_only),
                Err(e) => {
                    tracing::warn!(%release_id, "supersede_pending lookup failed; only a same-branch release may overtake: {e:#}");
                    true
                }
            };
            let overtaken = if same_branch_only && branch.is_none() {
                Ok(crate::services::newest_wins::Overtaken::No)
            } else {
                crate::services::newest_wins::retire_if_overtaken(
                    &self.release_event_store,
                    &self.nats,
                    &release_state,
                    &dest.name,
                    branch.as_deref().filter(|_| same_branch_only),
                )
                .await
            };
            match overtaken {
                Ok(crate::services::newest_wins::Overtaken::Superseded) => {
                    tracing::info!(%release_id, destination = %dest.name, "deploy superseded: a newer release is already deployed to this destination");
                    return Ok(());
                }
                Ok(crate::services::newest_wins::Overtaken::WaitsFor(newer)) => {
                    tracing::info!(%release_id, destination = %dest.name, %newer, "deploy waits: newer release {newer} is queued or deploying to this destination");
                    return Ok(());
                }
                Ok(crate::services::newest_wins::Overtaken::No) => {}
                Err(e) => {
                    tracing::warn!(%release_id, "newest-wins check failed, leaving the deploy queued: {e:#}");
                    self.defer(release_id).await;
                    return Ok(());
                }
            }
            match crate::services::newest_wins::deploy_in_flight(
                &self.release_event_store.db,
                &release_state,
            )
            .await
            {
                Ok(None) => {}
                Ok(Some(running)) => {
                    tracing::info!(%release_id, destination = %dest.name, %running, "deploy waits: release {running} is still deploying to this destination");
                    if let Err(e) = crate::services::newest_wins::move_to_back_of_sweep(
                        &self.release_event_store.db,
                        release_id,
                    )
                    .await
                    {
                        tracing::warn!(%release_id, "could not requeue the waiting deploy: {e:#}");
                    }
                    return Ok(());
                }
                Err(e) => {
                    tracing::warn!(%release_id, "in-flight deploy check failed, leaving the deploy queued: {e:#}");
                    self.defer(release_id).await;
                    return Ok(());
                }
            }
        }

        if retry.is_none()
            && crate::services::plan_guard::waits_for_outstanding_plan(
                &self.release_event_store.db,
                &self.event_store,
                &self.nats,
                &self.policy_registry,
                &release_state,
            )
            .await
        {
            return Ok(());
        }

        let dest_index = DestinationIndex {
            organisation: dest.destination_type.organisation.clone(),
            name: dest.destination_type.name.clone(),
            version: dest.destination_type.version,
        };

        let (_, project_name) = self
            .release_registry
            .get_project_context(&release_state.project_id)
            .await
            .unwrap_or_else(|_| (dest.organisation.clone(), "unknown".into()));

        let release_item = ReleaseItem {
            id: release_id,
            release_intent_id: release_state.release_intent_id,
            artifact: release_state.artifact_id,
            project_id: release_state.project_id,
            destination_id: release_state.destination_id,
            status: release_state.status.clone(),
            project: project_name,
        };

        let _claim = match self.drain.begin_claim().await {
            Ok(claim) => claim,
            Err(refusal) => {
                tracing::info!(%release_id, "{refusal} — leaving release queued for another replica");
                return Ok(());
            }
        };

        if let Some((runner_id, work_sender)) = self.runner_manager.try_assign(&dest_index).await {
            if let Err(e) = self
                .release_event_store
                .emit_event(
                    release_id,
                    ReleaseEventType::Assigned,
                    EventPayload {
                        runner_id: Some(runner_id.clone()),
                        ..Default::default()
                    },
                    None,
                )
                .await
            {
                tracing::debug!(%release_id, "skipping release (already transitioned): {e}");
                return Ok(());
            }

            let purpose = secret_refs::release_purpose(release_id, &dest.name);
            let resolved = match secret_refs::resolve_destination(
                &self.secret_store,
                &mut dest,
                Some(&release_item.project),
                &purpose,
            )
            .await
            {
                Ok(resolved) => resolved,
                Err(e) => {
                    self.runner_manager.release_completed(&runner_id).await;
                    return self
                        .fail_before_start(&release_item, &format!("{e:#}"))
                        .await;
                }
            };
            let dispatch_logger =
                DestinationLogger::new(release_item.clone(), self.release_log_registry.clone());
            secret_refs::log_used(&dispatch_logger, &resolved);

            let token = self
                .release_token_registry
                .create_token(
                    ReleaseTokenScope {
                        release_id,
                        release_intent_id: release_state.release_intent_id,
                        artifact_id: release_state.artifact_id,
                        destination_id: release_state.destination_id,
                        project_id: release_state.project_id,
                        environment: dest.environment.clone(),
                        runner_id: runner_id.clone(),
                    },
                    Duration::from_secs(3600),
                )
                .await?;

            let dest_cap = forest_grpc_interface::DestinationCapability {
                organisation: dest.destination_type.organisation.clone(),
                name: dest.destination_type.name.clone(),
                version: dest.destination_type.version as u64,
            };

            let mode = if release_state.mode == "plan" {
                ReleaseMode::Plan
            } else {
                ReleaseMode::Deploy
            };

            let artifact_store = if dest.destination_type.organisation == "forest"
                && dest.destination_type.name == "terraform"
            {
                let project_id = release_state.project_id.to_string();
                let state_id = self.tf_state.resolve_state_id(&dest, &project_id).await?;
                report_stale_lock_check(
                    &dispatch_logger,
                    &state_id,
                    self.tf_state
                        .check_stale_lock(&state_id, &release_item)
                        .await,
                );
                let password = self
                    .tf_state
                    .runner_credential(&state_id, release_id, &runner_id);
                let (url, _, _) = self.tf_state.addresses(&state_id);
                let id = state_id;
                Some(ReleaseArtifactStore {
                    id,
                    url,
                    username: "forest-terraform-v1".to_string(),
                    password,
                })
            } else {
                None
            };

            let assignment = WorkAssignment {
                release_token: token,
                release_id: release_id.to_string(),
                release_intent_id: release_state.release_intent_id.to_string(),
                artifact_id: release_state.artifact_id.to_string(),
                destination_id: release_state.destination_id.to_string(),
                destination: Some(DestinationInfo {
                    name: dest.name.clone(),
                    environment: dest.environment.clone(),
                    metadata: dest.metadata.clone(),
                    r#type: Some(dest_cap),
                    organisation: dest.organisation.clone(),
                    masked_keys: resolved.keys.clone(),
                }),
                mode: mode.into(),
                artifact_store,
            };

            match work_sender.send(assignment).await {
                Ok(()) => {
                    tracing::info!(
                        runner_id = %runner_id,
                        %release_id,
                        destination = %dest.name,
                        "assigned release to remote runner"
                    );
                    return Ok(());
                }
                Err(_) => {
                    tracing::warn!(
                        runner_id = %runner_id,
                        "failed to send work to runner (channel closed)"
                    );
                    self.release_event_store
                        .emit_event(
                            release_id,
                            ReleaseEventType::Failed,
                            EventPayload {
                                error_message: Some("runner unavailable (channel closed)".into()),
                                ..Default::default()
                            },
                            None,
                        )
                        .await?;

                    if let Err(e) = release_finalizer::send_notification(
                        &self.release_registry,
                        &self.notification_registry,
                        &self.destination_registry,
                        &release_item,
                        ReleaseStatus::Failed,
                        Some("runner unavailable (channel closed)"),
                    )
                    .await
                    {
                        tracing::warn!("failed to create failure notification: {e:#}");
                    }
                    return Ok(());
                }
            }
        }

        if self.disable_in_process {
            tracing::info!(
                %release_id,
                destination = %dest_index,
                "no remote runner available, in-process disabled — leaving queued"
            );
            self.defer(release_id).await;
            return Ok(());
        }

        if let Err(closed) = self.drain.accepting_work() {
            tracing::info!(%release_id, "{closed} — leaving release queued for another replica");
            return Ok(());
        }

        tracing::info!(%release_id, destination = %dest.name, "assigning release to in-process executor");

        let job = match self.release_jobs_mode {
            ReleaseJobsMode::On => {
                let claim_sent = tokio::time::Instant::now();
                let kind = if release_state.mode == "plan" {
                    JobKind::Plan
                } else {
                    JobKind::Apply
                };
                let owner = format!("embedded:{}", crate::replicas::replica_name());
                match self
                    .release_jobs
                    .offer_and_claim(release_id, kind, &owner, "in-process")
                    .await?
                {
                    Some(job) => {
                        let keeper =
                            LeaseKeeper::start(self.release_jobs.clone(), job.clone(), claim_sent);
                        Some((job, keeper))
                    }
                    None => return Ok(()),
                }
            }
            ReleaseJobsMode::Off => {
                if let Err(e) = self
                    .release_event_store
                    .emit_event(
                        release_id,
                        ReleaseEventType::Assigned,
                        EventPayload {
                            runner_id: Some("in-process".into()),
                            ..Default::default()
                        },
                        None,
                    )
                    .await
                {
                    tracing::debug!(%release_id, "skipping release (already transitioned): {e}");
                    return Ok(());
                }

                tracing::debug!(%release_id, "transitioning to RUNNING (in-process)");
                self.release_event_store
                    .emit_event(
                        release_id,
                        ReleaseEventType::Started,
                        EventPayload::default(),
                        None,
                    )
                    .await?;
                None
            }
        };

        let dest_svc = self.destinations.get_destination(
            &dest.destination_type.organisation,
            &dest.destination_type.name,
            dest.destination_type.version,
        );
        let (dest_svc, job) = match (dest_svc, job) {
            (Some(dest_svc), job) => (dest_svc, job),
            (None, job) => {
                let missing =
                    anyhow::anyhow!("no implementation of: {} exists", dest.destination_type);
                let Some((job, keeper)) = job else {
                    return Err(missing);
                };
                let logger =
                    DestinationLogger::new(release_item.clone(), self.release_log_registry.clone());
                return self
                    .finish_job(
                        &job,
                        keeper,
                        Err(missing),
                        false,
                        &release_item,
                        &logger,
                        &dest.name,
                    )
                    .await;
            }
        };

        let purpose = secret_refs::release_purpose(release_id, &dest.name);
        let resolved = secret_refs::resolve_destination(
            &self.secret_store,
            &mut dest,
            Some(&release_item.project),
            &purpose,
        )
        .await;
        let logger =
            DestinationLogger::new(release_item.clone(), self.release_log_registry.clone())
                .with_masks(
                    resolved
                        .as_ref()
                        .map(|r| r.masks.clone())
                        .unwrap_or_default(),
                );

        if let Some((job, keeper)) = job {
            return self
                .run_job(
                    job,
                    keeper,
                    dest_svc,
                    dest,
                    release_item,
                    logger,
                    resolved,
                    release_state.mode == "plan",
                )
                .await;
        }

        let heartbeat_token = tokio_util::sync::CancellationToken::new();
        let _heartbeat_stops_with_this_task = heartbeat_token.clone().drop_guard();
        let heartbeat_cancel = heartbeat_token.clone();
        let heartbeat_store = self.release_event_store.clone();
        tokio::spawn(async move {
            let mut interval = tokio::time::interval(std::time::Duration::from_secs(30));
            interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
            loop {
                tokio::select! {
                    _ = heartbeat_cancel.cancelled() => break,
                    _ = interval.tick() => {
                        if let Err(e) = heartbeat_store.heartbeat_release(&release_id).await {
                            tracing::warn!(%release_id, "failed to send heartbeat: {e}");
                        }
                    }
                }
            }
        });

        let is_plan_mode = release_state.mode == "plan";

        let result = self.drain.run_release(async {
            let resolved = resolved?;
            secret_refs::log_used(&logger, &resolved);
            if is_plan_mode {
                if !dest_svc.supports_plan() {
                    dest_svc.prepare(&logger, &release_item, &dest).await?;
                }
                let plan_output = dest_svc.plan(&logger, &release_item, &dest).await?;
                if let Some(output) = plan_output {
                    let output = plan_output_for_storage(&dest, output, &logger);
                    let saved = crate::services::release_pipeline::seal_plan_output(
                        &self.release_event_store.db,
                        release_id,
                        &output,
                    )
                    .await?;
                    anyhow::ensure!(
                        saved,
                        "plan output was already sealed or release is not a plan"
                    );
                }
            } else {
                dest_svc.prepare(&logger, &release_item, &dest).await?;
                dest_svc.release(&logger, &release_item, &dest).await?;

                if let Err(e) = crate::services::release_health::seed_pending(
                    &self.release_event_store.db,
                    &self.nats,
                    release_item.release_intent_id,
                    release_item.id,
                    &dest.name,
                    &dest.environment,
                    &dest.organisation,
                    &release_item.project,
                )
                .await
                {
                    tracing::warn!(%release_id, error = %e, "failed to seed health observation");
                }
            }
            Ok::<(), anyhow::Error>(())
        })
        .await;

        heartbeat_token.cancel();

        match result {
            Ok(()) => {
                self.release_event_store
                    .emit_event(
                        release_id,
                        ReleaseEventType::Succeeded,
                        EventPayload::default(),
                        None,
                    )
                    .await?;

                tracing::info!(%release_id, destination = %dest.name, "release succeeded (in-process)");

                if let Err(e) = release_finalizer::send_notification(
                    &self.release_registry,
                    &self.notification_registry,
                    &self.destination_registry,
                    &release_item,
                    ReleaseStatus::Succeeded,
                    None,
                )
                .await
                {
                    tracing::warn!("failed to create success notification: {e:#}");
                }
            }
            Err(e) => {
                let e = logger.mask(&format!("{e:#}"));
                tracing::warn!(%release_id, destination = %dest.name, "release failed (in-process): {e}");

                if let Err(e2) = self.tf_state.release_locks_held_by(release_id).await {
                    tracing::warn!(%release_id, "failed to release the failed release's terraform state lock: {e2:#}");
                }

                self.release_event_store
                    .emit_event(
                        release_id,
                        ReleaseEventType::Failed,
                        EventPayload {
                            error_message: Some(e.clone()),
                            ..Default::default()
                        },
                        None,
                    )
                    .await?;

                if let Err(e2) = release_finalizer::send_notification(
                    &self.release_registry,
                    &self.notification_registry,
                    &self.destination_registry,
                    &release_item,
                    ReleaseStatus::Failed,
                    Some(&e),
                )
                .await
                {
                    tracing::warn!("failed to create failure notification: {e2:#}");
                }
            }
        }

        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    async fn run_job(
        &self,
        job: JobScope,
        keeper: LeaseKeeper,
        dest_svc: &crate::destinations::DestinationService,
        dest: forest_models::Destination,
        release_item: ReleaseItem,
        logger: DestinationLogger,
        resolved: anyhow::Result<secret_refs::Resolved>,
        is_plan_mode: bool,
    ) -> anyhow::Result<()> {
        let release_id = release_item.id;
        let stop = CancellationToken::new();
        let capped = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let _stop_watch = tokio::spawn({
            let (lost, stop, capped, run_cap) = (
                keeper.lost.clone(),
                stop.clone(),
                capped.clone(),
                self.run_cap,
            );
            async move {
                tokio::select! {
                    _ = lost.cancelled() => {}
                    _ = tokio::time::sleep(run_cap) => {
                        capped.store(true, std::sync::atomic::Ordering::SeqCst);
                    }
                }
                stop.cancel();
            }
        })
        .abort_handle();
        let _stop_watch = AbortOnDrop(_stop_watch);

        let current = release_jobs::CurrentJob {
            job: job.clone(),
            jobs: self.release_jobs.clone(),
        };
        let provider_plan = crate::services::newest_wins::applies_to(
            &dest.destination_type.organisation,
            &dest.destination_type.name,
        );
        let work = release_jobs::with_job(Some(current), async {
            let resolved = resolved?;
            secret_refs::log_used(&logger, &resolved);
            if is_plan_mode {
                if !dest_svc.supports_plan() {
                    dest_svc.prepare(&logger, &release_item, &dest).await?;
                }
                let plan_output = dest_svc.plan(&logger, &release_item, &dest).await?;
                if let Some(output) = plan_output {
                    if provider_plan {
                        self.release_jobs
                            .write_provider_plan_seal(&job, release_id, &output)
                            .await?;
                    } else {
                        let output = logger.mask(&output);
                        self.release_jobs
                            .write_plan_output(&job, release_id, &output)
                            .await?;
                    }
                }
            } else {
                if self.release_jobs.prior_apply_started(&job).await? {
                    verify_interrupted_apply(dest_svc, &logger, &release_item, &dest).await?;
                } else {
                    dest_svc.prepare(&logger, &release_item, &dest).await?;
                    dest_svc.release(&logger, &release_item, &dest).await?;
                }

                if let Err(e) = crate::services::release_health::seed_pending(
                    &self.release_event_store.db,
                    &self.nats,
                    release_item.release_intent_id,
                    release_item.id,
                    &dest.name,
                    &dest.environment,
                    &dest.organisation,
                    &release_item.project,
                )
                .await
                {
                    tracing::warn!(%release_id, error = %e, "failed to seed health observation");
                }
            }
            Ok::<(), anyhow::Error>(())
        });
        let result = self.drain.run_release_stoppable(work, stop).await;

        let capped = capped.load(std::sync::atomic::Ordering::SeqCst);
        self.finish_job(
            &job,
            keeper,
            result,
            capped,
            &release_item,
            &logger,
            &dest.name,
        )
        .await
    }

    /// Reports the run's result through the job's fence, unless the holder
    /// lost its lease: then it reports nothing and the watchdog fails the
    /// release. The lease is kept until the outcome is recorded.
    #[allow(clippy::too_many_arguments)]
    async fn finish_job(
        &self,
        job: &JobScope,
        keeper: LeaseKeeper,
        result: anyhow::Result<()>,
        capped: bool,
        release_item: &ReleaseItem,
        logger: &DestinationLogger,
        destination: &str,
    ) -> anyhow::Result<()> {
        let release_id = release_item.id;
        if keeper.lost.is_cancelled() {
            tracing::warn!(
                %release_id,
                job_id = %job.job_id,
                fence = job.fence,
                "release job lost its lease: reporting nothing, the lease watchdog fails it"
            );
            return Ok(());
        }

        if let Err(e) = &result
            && !capped
            && self.release_jobs.retries()
            && let Some(tofu_exit) = crate::release_drain::interruption(e)
        {
            let after = self
                .release_jobs
                .interrupt(job, InterruptReason::Drained, tofu_exit)
                .await?;
            drop(keeper);
            tracing::warn!(
                %release_id,
                job_id = %job.job_id,
                destination,
                ?after,
                "release step interrupted by this replica's shutdown: {e:#}"
            );
            if let Some(AfterInterrupt::Failed { error }) = after {
                self.notify_outcome(release_item, ReleaseStatus::Failed, Some(&error))
                    .await;
            }
            return Ok(());
        }

        let (outcome, error) = match &result {
            Ok(()) => (Outcome::Succeeded, None),
            Err(e) if capped => (
                Outcome::Failed,
                Some(logger.mask(&format!(
                    "the release ran longer than the run cap of {} minutes \
                     (FOREST_RELEASE_JOB_RUN_CAP_MINUTES) and was interrupted: {e:#}",
                    self.run_cap.as_secs() / 60
                ))),
            ),
            Err(e) => (Outcome::Failed, Some(logger.mask(&format!("{e:#}")))),
        };
        let completion = self
            .release_jobs
            .complete(job, outcome, error.clone())
            .await?;
        drop(keeper);
        if completion != Completion::Released {
            return Ok(());
        }

        let status = match outcome {
            Outcome::Succeeded => {
                tracing::info!(%release_id, destination, "release succeeded (in-process job)");
                ReleaseStatus::Succeeded
            }
            Outcome::Failed => {
                tracing::warn!(
                    %release_id,
                    destination,
                    "release failed (in-process job): {}",
                    error.as_deref().unwrap_or_default()
                );
                ReleaseStatus::Failed
            }
        };
        self.notify_outcome(release_item, status, error.as_deref())
            .await;
        Ok(())
    }

    async fn notify_outcome(
        &self,
        release_item: &ReleaseItem,
        status: ReleaseStatus,
        error: Option<&str>,
    ) {
        if let Err(e) = release_finalizer::send_notification(
            &self.release_registry,
            &self.notification_registry,
            &self.destination_registry,
            release_item,
            status,
            error,
        )
        .await
        {
            tracing::warn!("failed to create release notification: {e:#}");
        }
    }

    async fn fail_before_start(
        &self,
        release_item: &ReleaseItem,
        message: &str,
    ) -> anyhow::Result<()> {
        tracing::warn!(release_id = %release_item.id, "release failed before it started: {message}");
        self.release_event_store
            .emit_event(
                release_item.id,
                ReleaseEventType::Failed,
                EventPayload {
                    error_message: Some(message.to_string()),
                    ..Default::default()
                },
                None,
            )
            .await?;

        if let Err(e) = release_finalizer::send_notification(
            &self.release_registry,
            &self.notification_registry,
            &self.destination_registry,
            release_item,
            ReleaseStatus::Failed,
            Some(message),
        )
        .await
        {
            tracing::warn!("failed to create failure notification: {e:#}");
        }
        Ok(())
    }
}

impl Component for Scheduler {
    fn info(&self) -> ComponentInfo {
        "forest-server/scheduler".into()
    }

    async fn run(&self, cancellation_token: CancellationToken) -> Result<(), MadError> {
        tracing::info!("scheduler starting, subscribing to forest.release.queued");

        let mut subscriber = self
            .nats
            .subscribe("forest.release.queued")
            .await
            .map_err(|e| MadError::Inner(e.into()))?;

        let mut sweep_interval = tokio::time::interval(Duration::from_secs(5));
        sweep_interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);

        tracing::info!(
            in_process = !self.inner.disable_in_process,
            "scheduler ready, sweep interval=5s"
        );

        loop {
            tokio::select! {
                _ = cancellation_token.cancelled() => {
                    break;
                }
                msg = subscriber.next() => {
                    if let Some(msg) = msg {
                        let payload = String::from_utf8_lossy(&msg.payload);
                        if let Ok(release_id) = payload.parse::<Uuid>() {
                            tracing::info!(%release_id, "received release via NATS");
                            self.dispatch(release_id);
                        } else {
                            tracing::warn!(payload = %payload, "received invalid NATS message (not a UUID)");
                        }
                    }
                }
                _ = sweep_interval.tick() => {
                    let inner = self.inner.clone();
                    tokio::spawn(async move {
                        if let Err(e) = sweep_queued(&inner).await {
                            tracing::error!("scheduler sweep error: {e:#}");
                        }
                    });
                }
            }
        }

        drop(subscriber);
        self.inner.drain.start_draining();

        Ok(())
    }
}

async fn sweep_queued(inner: &SchedulerInner) -> anyhow::Result<()> {
    if inner.drain.accepting_work().is_err() {
        return Ok(());
    }

    let queued = inner.release_event_store.pick_queued_releases(10).await?;

    if !queued.is_empty() {
        tracing::info!(count = queued.len(), "sweep found queued releases");
    }

    for release in queued {
        let inner = inner.clone();
        let release_id = release.release_id;
        inner.drain.clone().spawn(async move {
            if let Err(e) = inner.handle_release(release_id).await {
                tracing::warn!(
                    %release_id,
                    "sweep: failed to handle release: {e:#}"
                );
            }
        });
    }

    Ok(())
}

fn plan_output_for_storage(
    dest: &forest_models::Destination,
    output: String,
    logger: &DestinationLogger,
) -> String {
    // Providers compare the approval seal byte-for-byte, unlike human-readable plans.
    if crate::services::newest_wins::applies_to(
        &dest.destination_type.organisation,
        &dest.destination_type.name,
    ) {
        output
    } else {
        logger.mask(&output)
    }
}

pub const INTERRUPTED_AFTER_APPLY_STARTED: &str = "apply was interrupted after it started";

/// An earlier attempt was interrupted after it had started applying. Applying
/// its plan again could apply something nobody approved over a half-written
/// state, so re-plan only: nothing left means the apply had landed.
async fn verify_interrupted_apply(
    dest_svc: &crate::destinations::DestinationService,
    logger: &DestinationLogger,
    release_item: &ReleaseItem,
    dest: &forest_models::Destination,
) -> anyhow::Result<()> {
    logger.log_stdout(
        "forest: an earlier attempt was interrupted while applying; re-planning to see what it left",
    );
    match dest_svc
        .remaining_changes(logger, release_item, dest)
        .await?
    {
        Some(0) => {
            logger.log_stdout(
                "forest: converged on retry: the interrupted apply had landed and nothing is left \
                 to apply",
            );
            Ok(())
        }
        Some(remaining) => anyhow::bail!(
            "{INTERRUPTED_AFTER_APPLY_STARTED}; the re-plan has {remaining} change{} left; review \
             it and release again",
            if remaining == 1 { "" } else { "s" }
        ),
        None => anyhow::bail!(
            "{INTERRUPTED_AFTER_APPLY_STARTED}, and destination type {} cannot re-plan to check \
             what landed; review it and release again",
            dest.destination_type
        ),
    }
}

struct AbortOnDrop(tokio::task::AbortHandle);

impl Drop for AbortOnDrop {
    fn drop(&mut self) {
        self.0.abort();
    }
}

pub trait SchedulerState {
    fn scheduler(
        &self,
        runner_manager: RunnerManager,
        disable_in_process: bool,
        drain: ReleaseDrain,
    ) -> Scheduler;
}

impl SchedulerState for State {
    fn scheduler(
        &self,
        runner_manager: RunnerManager,
        disable_in_process: bool,
        drain: ReleaseDrain,
    ) -> Scheduler {
        Scheduler::new(self, runner_manager, disable_in_process, drain)
    }
}
