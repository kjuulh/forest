use forest_domain::policies::config::PolicyType;

use std::{sync::Arc, time::Duration};

use anyhow::Context;
use forest_features::RecordReleaseHealth;
use forest_grpc_interface::{DestinationInfo, ReleaseArtifactStore, ReleaseMode, WorkAssignment};
use forest_models::ReleaseStatus;
use forest_persistence::repositories::{
    destinations::Destinations, notifications::Notifications, release_health::HealthTarget,
};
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
        terraform_plans::TerraformPlanStore,
        terraformv1::{TerraformStateStore, TerraformStateStoreState, report_stale_lock_check},
    },
    domains::release_job::{InterruptReason, JobKind, Outcome},
    release_drain::ReleaseDrain,
    runner_manager::RunnerManager,
    secret_refs::{self, TerraformPhase},
    secrets::SecretStore,
    services::{
        event_bus::{EventBus, EventBusState},
        policy::{PolicyRegistry, PolicyRegistryState},
        release_event_store::{
            DestinationUnavailable, EventPayload, InvalidTransition, ReleaseEventStore,
            ReleaseEventStoreState, ReleaseEventType,
        },
        release_finalizer,
        release_jobs::{
            self, AfterInterrupt, Completion, JobScope, LeaseKeeper, LeaseKeeperTiming,
            ReleaseJobs, ReleaseJobsMode, ReleaseJobsState,
        },
        release_logs_registry::{ReleaseLogsRegistry, ReleaseLogsRegistryState},
        release_registry::{ReleaseItem, ReleaseRegistry, ReleaseRegistryState},
        release_token_registry::{
            ReleaseTokenRegistry, ReleaseTokenRegistryState, ReleaseTokenScope,
        },
    },
    state::{DestinationsState, NotificationsState, ReleaseHealthState},
};

#[derive(Clone)]
struct SchedulerInner {
    release_registry: ReleaseRegistry,
    release_log_registry: ReleaseLogsRegistry,
    destination_registry: Destinations,
    notification_registry: Notifications,
    record_release_health: RecordReleaseHealth,
    destinations: DestinationServices,
    runner_manager: RunnerManager,
    release_token_registry: ReleaseTokenRegistry,
    release_event_store: ReleaseEventStore,
    event_bus: EventBus,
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
    lease_keeper_timing: LeaseKeeperTiming,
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
                destination_registry: state.destination_reads(),
                notification_registry: state.notifications(),
                record_release_health: state.record_release_health(),
                runner_manager,
                release_token_registry: state.release_token_registry(),
                release_event_store: state.release_event_store(),
                event_bus: state.event_bus(),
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
                lease_keeper_timing: LeaseKeeperTiming::default(),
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

    #[doc(hidden)]
    pub fn with_lease_keeper_timing_for_test(
        mut self,
        heartbeat_every: Duration,
        heartbeat_timeout: Duration,
        self_fence_after: Duration,
    ) -> Self {
        Arc::get_mut(&mut self.inner)
            .expect("configured before it runs")
            .lease_keeper_timing = LeaseKeeperTiming {
            heartbeat_every,
            heartbeat_timeout,
            self_fence_after,
        };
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

struct DispatchTarget {
    destination: forest_models::Destination,
    branch: Option<String>,
    retry: Option<i32>,
    preview: bool,
}

impl SchedulerInner {
    async fn reject_queued(&self, release_id: Uuid, reason: String) -> anyhow::Result<()> {
        self.release_event_store
            .reject_queued(release_id, reason)
            .await?;
        self.fail_preview_release(release_id, "unavailable").await;
        Ok(())
    }

    async fn fail_preview_release(&self, release_id: Uuid, code: &'static str) {
        crate::release_reaper::mark_preview_failed(
            &self.release_event_store,
            &self.release_registry,
            &self.destination_registry,
            &self.event_bus,
            release_id,
            code,
        )
        .await;
    }

    // Revalidate the queued work, including retries, before either executor
    // can claim it. Return None only after recording the terminal refusal.
    async fn dispatch_target(
        &self,
        release: &crate::services::release_event_store::ReleaseState,
    ) -> anyhow::Result<Option<DispatchTarget>> {
        // A missing destination is a lookup error, not an authorization
        // refusal. Do not retire queued work before its target resolves.
        let mut destination = self
            .destination_registry
            .get(&release.destination_id)
            .await?
            .context("failed to find a destination")?;
        let (branch, preview) = match self.release_registry.dispatch_authority(release).await {
            Ok(authority) => authority,
            Err(error) => {
                let reason = error.downcast::<forest_domain::direct_route::ReleaseRefused>()?;
                self.reject_queued(release.release_id, reason.to_string())
                    .await?;
                return Ok(None);
            }
        };
        if let Err(reason) = crate::services::destination_selector::scope_for_execution(
            &mut destination,
            release.project_id,
        ) {
            self.reject_queued(release.release_id, reason.to_owned())
                .await?;
            return Ok(None);
        }
        let retry = match self.release_jobs_mode {
            ReleaseJobsMode::On => self.release_jobs.retry_attempt(release.release_id).await?,
            ReleaseJobsMode::Off => None,
        };
        if preview && (self.release_jobs_mode != ReleaseJobsMode::On || self.disable_in_process) {
            self.reject_queued(
                release.release_id,
                "pull request previews require a leased local plan".into(),
            )
            .await?;
            return Ok(None);
        }
        Ok(Some(DispatchTarget {
            destination,
            branch,
            retry,
            preview,
        }))
    }

    /// `false` when a newer preview of the same pull request cancelled this one.
    async fn newest_preview_of_its_pull_request(&self, release_id: Uuid) -> anyhow::Result<bool> {
        let open: Vec<(Uuid, String)> = sqlx::query_as(
            "SELECT rs.release_id, COALESCE(a.slug, rs.release_intent_id::text)
             FROM release_states me
             JOIN release_intents mi ON mi.id = me.release_intent_id
             JOIN annotations ma ON ma.id = mi.annotation_id
             JOIN release_states rs
               ON rs.project_id = me.project_id AND rs.destination_id = me.destination_id
             JOIN release_intents i ON i.id = rs.release_intent_id
             JOIN annotations a ON a.id = i.annotation_id
             WHERE me.release_id = $1
               AND ma.metadata ? 'forest_pr_preview'
               AND a.metadata ? 'forest_pr_preview'
               AND (rs.release_id = me.release_id
                    OR (rs.status IN ('QUEUED', 'ASSIGNED', 'RUNNING')
                        AND a.metadata->>'forest_pr_number' = ma.metadata->>'forest_pr_number'
                        AND lower(a.ref->>'repo_url') = lower(ma.ref->>'repo_url')
                        AND (a.ref->>'commit_sha' = ma.ref->>'commit_sha'
                             OR (a.actor_type = 'service_account' AND ma.actor_type = 'service_account'))))
             ORDER BY rs.queued_at DESC, rs.release_id DESC",
        )
        .bind(release_id)
        .fetch_all(&self.release_event_store.db)
        .await
        .context("find other previews of the pull request")?;
        let Some((newest, newest_slug)) = open.first().cloned() else {
            return Ok(true);
        };
        for (older, _) in open.iter().skip(1) {
            let reason = format!(
                "superseded by release {newest_slug}, a newer preview of this pull request"
            );
            match self.release_jobs.cancel(*older, &reason, true).await {
                Ok(true) => {
                    tracing::info!(release_id = %older, newer = %newest, "cancelled an older preview of the pull request");
                    self.fail_preview_release(*older, "stale").await;
                }
                Ok(false) => {}
                Err(e) => {
                    tracing::warn!(release_id = %older, "could not cancel an older preview: {e:#}")
                }
            }
        }
        Ok(newest == release_id)
    }

    async fn assign_without_job(&self, release_id: Uuid, runner: String) -> anyhow::Result<bool> {
        match self
            .release_event_store
            .emit_event(
                release_id,
                ReleaseEventType::Assigned,
                EventPayload {
                    runner_id: Some(runner),
                    ..Default::default()
                },
                None,
            )
            .await
        {
            Ok(()) => Ok(true),
            Err(error) if error.is::<InvalidTransition>() => Ok(false),
            Err(error) => Err(error),
        }
    }

    async fn handle_release(&self, release_id: Uuid) -> anyhow::Result<()> {
        match self.try_dispatch(release_id).await {
            Err(error) if error.is::<DestinationUnavailable>() => {
                // Both the legacy assignment and the leased job have rolled
                // back. Fail only if this release is still in the queue.
                self.reject_queued(release_id, error.to_string()).await
            }
            result => result,
        }
    }

    async fn try_dispatch(&self, release_id: Uuid) -> anyhow::Result<()> {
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

        let Some(DispatchTarget {
            destination: mut dest,
            branch,
            retry,
            preview,
        }) = self.dispatch_target(&release_state).await?
        else {
            return Ok(());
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

        if preview && !self.newest_preview_of_its_pull_request(release_id).await? {
            return Ok(());
        }

        let collapse = if retry.is_some() || preview {
            Ok((crate::services::supersede::Verdict::Proceed, Vec::new()))
        } else {
            crate::services::supersede::collapse_queue_with_superseded(
                &self.release_event_store,
                &self.policy_registry,
                &self.nats,
                release_id,
                release_state.project_id,
                release_state.destination_id,
                &dest.environment,
            )
            .await
        };
        match collapse {
            Ok((verdict, superseded)) => {
                for id in superseded {
                    self.fail_preview_release(id, "stale").await;
                }
                match verdict {
                    crate::services::supersede::Verdict::Proceed => {}
                    crate::services::supersede::Verdict::Superseded => {
                        tracing::info!(
                            %release_id,
                            destination = %dest.name,
                            "release superseded by a newer pending release for the same target"
                        );
                        return Ok(());
                    }
                    crate::services::supersede::Verdict::LeftQueue => {
                        tracing::debug!(
                            %release_id,
                            destination = %dest.name,
                            "release is no longer queued — another scheduler retired or \
                             claimed it while this one was deciding"
                        );
                        return Ok(());
                    }
                }
            }
            Err(e) => {
                tracing::warn!(
                    %release_id,
                    "supersede check failed, dispatching as normal: {e:#}"
                );
            }
        }

        if retry.is_none()
            && !preview
            && crate::services::plan_guard::saves_plans(
                &dest.destination_type.organisation,
                &dest.destination_type.name,
            )
        {
            match crate::services::supersede::retire_if_contained(
                &self.release_event_store,
                &self.nats,
                &release_state,
                &dest.name,
            )
            .await
            {
                Ok(true) => return Ok(()),
                Ok(false) => {}
                Err(e) => {
                    tracing::warn!(
                        %release_id,
                        "descendant check failed, dispatching as normal: {e:#}"
                    );
                }
            }
        }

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
                return Ok(());
            }
        };

        if let Some(eval) = evaluations
            .iter()
            .find(|eval| !eval.passed && eval.policy_type == PolicyType::BranchRestriction)
        {
            let reason = format!("blocked by policy '{}': {}", eval.policy_name, eval.reason);
            return self.reject_queued(release_id, reason).await;
        }
        for eval in evaluations.iter().filter(|_| retry.is_none() && !preview) {
            if !eval.passed && eval.policy_type == PolicyType::SoakTime {
                tracing::debug!(
                    %release_id,
                    policy = %eval.policy_name,
                    env = %dest.environment,
                    "scheduler: release deferred by soak_time policy — {}",
                    eval.reason,
                );
                return Ok(());
            }
        }

        if retry.is_none()
            && !preview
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

        // Previews require a local lease; phase credentials and module mirrors
        // are also configured only for the in-process executor.
        if !preview
            && !secret_refs::has_phase_credentials(&dest.metadata)
            && !dest
                .metadata
                .contains_key(forest_infrastructure::ports::terraform::NORMAL_MODULE_MIRROR_KEY)
            && let Some((runner_id, work_sender)) =
                self.runner_manager.try_assign(&dest_index).await
        {
            if !self
                .assign_without_job(release_id, runner_id.clone())
                .await?
            {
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
                        let keeper = LeaseKeeper::start(
                            self.release_jobs.clone(),
                            job.clone(),
                            claim_sent,
                            self.lease_keeper_timing,
                        );
                        Some((job, keeper))
                    }
                    None => return Ok(()),
                }
            }
            ReleaseJobsMode::Off => {
                if !self
                    .assign_without_job(release_id, "in-process".into())
                    .await?
                {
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

        let is_plan_mode = release_state.mode == "plan";
        let purpose = secret_refs::release_purpose(release_id, &dest.name);
        let resolved = async {
            let reconcile = match &job {
                Some((job, _)) if !is_plan_mode => {
                    self.release_jobs.prior_apply_started(job).await?
                }
                _ => false,
            };
            if !is_plan_mode && !reconcile && secret_refs::has_phase_credentials(&dest.metadata) {
                anyhow::ensure!(
                    TerraformPlanStore::new(self.release_event_store.db.clone())
                        .has_saved(release_item.release_intent_id, release_item.destination_id)
                        .await?,
                    "Terraform phase credentials require a saved plan from this release"
                );
            }
            let credentials = secret_refs::resolve_for_phase(
                &self.secret_store,
                &mut dest,
                Some(&release_item.project),
                &purpose,
                if preview {
                    TerraformPhase::Preview
                } else if is_plan_mode || reconcile {
                    TerraformPhase::Plan
                } else {
                    TerraformPhase::Apply
                },
            )
            .await?;
            Ok::<_, anyhow::Error>((credentials, reconcile))
        }
        .await;
        let logger =
            DestinationLogger::new(release_item.clone(), self.release_log_registry.clone())
                .with_masks(
                    resolved
                        .as_ref()
                        .map(|(r, _)| r.masks.clone())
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

        let result = self
            .drain
            .run_release(async {
                let (resolved, _) = resolved?;
                secret_refs::log_used(&logger, &resolved);
                resolved.scope(async {
            if is_plan_mode {
                if !dest_svc.supports_plan() {
                    dest_svc.prepare(&logger, &release_item, &dest).await?;
                }
                let plan_output = dest_svc.plan(&logger, &release_item, &dest).await?;
                if let Some(output) = plan_output {
                    let output = logger.mask(&output);
                    sqlx::query!(
                        "UPDATE release_states SET plan_output = $2 WHERE release_id = $1",
                        release_id,
                        output,
                    )
                    .execute(&self.release_event_store.db)
                    .await?;
                }
            } else {
                dest_svc.prepare(&logger, &release_item, &dest).await?;
                dest_svc.release(&logger, &release_item, &dest).await?;

                if let Err(e) = self.record_release_health.seed_pending(&HealthTarget {
                    release_intent_id: release_item.release_intent_id,
                    release_id: release_item.id,
                    destination_name: &dest.name,
                    environment: &dest.environment,
                    organisation: &dest.organisation,
                    project: &release_item.project,
                })
                .await
                {
                    tracing::warn!(%release_id, error = %e, "failed to seed health observation");
                }
            }
            Ok::<(), anyhow::Error>(())
            }).await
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
                self.fail_preview_release(release_id, "execution_failed")
                    .await;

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
        resolved: anyhow::Result<(secret_refs::Resolved, bool)>,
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
        let work = release_jobs::with_job(Some(current), async {
            let (resolved, reconcile) = resolved?;
            secret_refs::log_used(&logger, &resolved);
            resolved
                .scope(async {
                    if is_plan_mode {
                        if !dest_svc.supports_plan() {
                            dest_svc.prepare(&logger, &release_item, &dest).await?;
                        }
                        let plan_output = dest_svc.plan(&logger, &release_item, &dest).await?;
                        if let Some(output) = plan_output {
                            let output = logger.mask(&output);
                            self.release_jobs
                                .write_plan_output(&job, release_id, &output)
                                .await?;
                        }
                    } else {
                        if reconcile {
                            verify_interrupted_apply(dest_svc, &logger, &release_item, &dest)
                                .await?;
                        } else {
                            dest_svc.prepare(&logger, &release_item, &dest).await?;
                            dest_svc.release(&logger, &release_item, &dest).await?;
                        }

                        if let Err(e) = self.record_release_health.seed_pending(&HealthTarget {
                            release_intent_id: release_item.release_intent_id,
                            release_id: release_item.id,
                            destination_name: &dest.name,
                            environment: &dest.environment,
                            organisation: &dest.organisation,
                            project: &release_item.project,
                        })
                        .await
                        {
                            tracing::warn!(%release_id, error = %e, "failed to seed health observation");
                        }
                    }
                    Ok(())
                })
                .await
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
                self.fail_preview_release(release_id, "execution_failed")
                    .await;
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
        let failure_code = result.as_ref().err().map(|_| {
            if capped {
                "timed_out"
            } else {
                "execution_failed"
            }
        });
        let completion = self
            .release_jobs
            .complete(job, outcome, error.clone())
            .await?;
        drop(keeper);
        if completion != Completion::Released {
            return Ok(());
        }
        if let Some(code) = failure_code {
            self.fail_preview_release(release_id, code).await;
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
        self.fail_preview_release(release_item.id, "unavailable")
            .await;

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
