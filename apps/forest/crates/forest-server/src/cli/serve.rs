use std::{net::SocketAddr, sync::Arc, time::Duration};

use forest_domain::protected_terraform_state::StateFact;
use forest_ecs_task::{EcsLifecycle, LocalTask, Timing};
use forest_features::commands::relay_outbox::{EventTypes, OutboxRelay};
use forest_infrastructure::ports::mire_append::MireAppend;
use forest_lifecycle::{Lifecycle, NoLifecycle};
use forest_persistence::outbox::PgOutbox;
use notmad::stage;

use crate::{
    checks::Checks,
    destinations::terraformv1::TerraformV1ServerState,
    grpc,
    intent_coordinator::IntentCoordinator,
    lifecycle::LifecycleDriver,
    oauth_reaper::OAuthReaper,
    release_drain::{HANDOVER_GRACE, INTERRUPT_GRACE, ReleaseDrain, staged_shutdown},
    release_reaper::ReleaseReaper,
    replicas::ReplicaHeartbeat,
    runner_manager::RunnerManager,
    scheduler::SchedulerState,
    servehttp::ServeHttp,
    services::release_jobs::{ReleaseJobWatchdog, ReleaseJobsMode},
    state::State,
    temp_dir::TempDirCleanup,
};

/// A job's terraform state credential lasts `RUNNER_TTL` (6 hours) and is
/// not renewed mid-run, so the cap leaves half an hour of it.
const MAX_RUN_CAP_MINUTES: u64 = 330;

#[derive(clap::Parser)]
pub struct ServeCommand {
    #[arg(long, env = "FOREST_HOST", default_value = "127.0.0.1:4040")]
    host: SocketAddr,

    #[arg(long, env = "FOREST_HTTP_HOST", default_value = "127.0.0.1:4042")]
    http_host: SocketAddr,

    #[arg(
        long,
        env = "FOREST_TERRAFORM_V1_HOST",
        default_value = "127.0.0.1:4041"
    )]
    terraform_host: SocketAddr,

    /// Disable in-process destination execution. Releases will only be
    /// dispatched to remote runners and will fail if no runner is available.
    #[arg(long, env = "FOREST_DISABLE_IN_PROCESS", default_value = "false")]
    disable_in_process: bool,

    /// Seconds in-flight releases get to finish after SIGTERM before they are
    /// interrupted and failed. The process exits within this plus 25 seconds,
    /// so the platform's stop grace period must be at least that. A lifecycle
    /// with a shorter stop budget lowers it to fit.
    #[arg(long, env = "FOREST_DRAIN_TIMEOUT_SECS", default_value_t = 1200)]
    drain_timeout_secs: u64,

    /// How the platform running this process tells it to stop claiming
    /// releases. `none` relies on SIGTERM alone. `ecs` adds ECS task
    /// protection while releases are held and pauses claiming once ECS stops
    /// the task or a newer deployment of its service takes over.
    #[arg(long, env = "FOREST_LIFECYCLE", value_enum, default_value_t = LifecycleKind::None)]
    lifecycle: LifecycleKind,

    /// Seconds ECS waits between SIGTERM and SIGKILL (the task's stopTimeout;
    /// at most 120 on Fargate). Caps the drain so releases get SIGINT first.
    #[arg(long, env = "FOREST_ECS_STOP_BUDGET_SECS", default_value_t = 120)]
    ecs_stop_budget_secs: u64,

    /// Run in-process releases as leased, fenced jobs. Off keeps the release
    /// path from before jobs; expiring the leases of jobs already running
    /// happens either way.
    #[arg(long, env = "FOREST_RELEASE_JOBS", value_enum, default_value = "off")]
    release_jobs: ReleaseJobsMode,

    /// Minutes a job-backed release may run before its own replica interrupts
    /// it and fails it (at most 330).
    #[arg(
        long,
        env = "FOREST_RELEASE_JOB_RUN_CAP_MINUTES",
        default_value_t = 180
    )]
    release_job_run_cap_minutes: u64,

    /// Days after which an organisation secret is re-sealed under a fresh
    /// data key and the current KMS key material. At least 1.
    #[arg(
        long,
        env = "FOREST_SECRETS_DATA_KEY_MAX_AGE_DAYS",
        default_value_t = 90
    )]
    secrets_data_key_max_age_days: u64,

    /// Build and shadow-read this release projection generation. Set only
    /// after every writer without transactional display capture has drained.
    #[arg(long, env = "FOREST_RELEASE_PROJECTION_GENERATION")]
    release_projection_generation: Option<std::num::NonZeroU32>,

    /// Activate the configured generation after backfill, barrier, and parity.
    #[arg(long, env = "FOREST_RELEASE_PROJECTION_ACTIVATE", num_args = 0..=1,
        default_missing_value = "true", action = clap::ArgAction::Set)]
    release_projection_activate: Option<bool>,

    /// Keep building the projection but serve only authoritative release reads.
    #[arg(long, env = "FOREST_RELEASE_PROJECTION_STRONG_READS", num_args = 0..=1,
        default_missing_value = "true", action = clap::ArgAction::Set)]
    release_projection_strong_reads: Option<bool>,

    /// Stop projection workers and force authoritative reads, overriding all settings.
    #[arg(long, env = "FOREST_RELEASE_PROJECTION_DISABLED")]
    release_projection_disabled: bool,
}

#[derive(Clone, Copy, PartialEq, Eq, clap::ValueEnum)]
enum LifecycleKind {
    None,
    Ecs,
}

impl ServeCommand {
    pub async fn execute(
        &self,
        state: &State,
        meter: Option<opentelemetry_sdk::metrics::SdkMeterProvider>,
    ) -> anyhow::Result<()> {
        state.set_in_process_disabled(self.disable_in_process);
        anyhow::ensure!(
            (1..=MAX_RUN_CAP_MINUTES).contains(&self.release_job_run_cap_minutes),
            "FOREST_RELEASE_JOB_RUN_CAP_MINUTES must be between 1 and {MAX_RUN_CAP_MINUTES}, \
             inside the 6-hour terraform state credential"
        );
        anyhow::ensure!(
            self.secrets_data_key_max_age_days >= 1,
            "FOREST_SECRETS_DATA_KEY_MAX_AGE_DAYS must be at least 1"
        );
        let ecs = match self.lifecycle {
            LifecycleKind::None => None,
            LifecycleKind::Ecs => {
                let task = LocalTask::from_env().ok_or_else(|| {
                    anyhow::anyhow!(
                        "FOREST_LIFECYCLE=ecs needs {} and {}, which only ECS sets",
                        forest_ecs_task::METADATA_ENV,
                        forest_ecs_task::AGENT_ENV
                    )
                })?;
                Some(EcsLifecycle::new(
                    Arc::new(task),
                    Timing {
                        stop_budget: Duration::from_secs(self.ecs_stop_budget_secs),
                        ..Timing::default()
                    },
                ))
            }
        };
        if ecs.is_none() && std::env::var_os(forest_ecs_task::METADATA_ENV).is_some() {
            tracing::warn!(
                drain_timeout_secs = self.drain_timeout_secs,
                "running on ECS without FOREST_LIFECYCLE=ecs: deploys do not wait for releases, \
                 and a drain longer than the task's stopTimeout ends in SIGKILL"
            );
        }
        let lifecycle: Arc<dyn Lifecycle> = match &ecs {
            Some(ecs) => Arc::new(ecs.clone()),
            None => Arc::new(NoLifecycle::default()),
        };
        let drain = ReleaseDrain::with_lifecycle(
            Duration::from_secs(self.drain_timeout_secs),
            INTERRUPT_GRACE,
            HANDOVER_GRACE,
            lifecycle,
        );
        state.set_release_drain(drain.clone());

        tracing::info!(
            release_jobs = ?self.release_jobs,
            drain_timeout_secs = drain.timeout().as_secs(),
            shutdown_budget_secs = drain.shutdown_budget().as_secs(),
            lifecycle = if ecs.is_some() { "ecs" } else { "none" },
            "graceful drain configured"
        );

        let mut mad = self.server(state, &drain, ecs, meter);
        tracing::info!(topology = %mad.topology().to_json(), "shutdown order");
        mad.run().await?;

        Ok(())
    }

    /// The server's components in shutdown order. Releases in flight at
    /// SIGTERM use the gRPC API, the terraform state backend, the heartbeat and
    /// the lifecycle, so those stop only after the drain. The reapers stop at
    /// once, because one running during the drain could fail a release that
    /// is still finishing.
    pub fn server(
        &self,
        state: &State,
        drain: &ReleaseDrain,
        ecs: Option<EcsLifecycle>,
        meter: Option<opentelemetry_sdk::metrics::SdkMeterProvider>,
    ) -> notmad::Mad {
        let runner_manager = RunnerManager::new();

        let mut at_sigterm = stage(
            state
                .scheduler(
                    runner_manager.clone(),
                    self.disable_in_process,
                    drain.clone(),
                )
                .with_release_jobs(
                    self.release_jobs,
                    Duration::from_secs(self.release_job_run_cap_minutes * 60),
                ),
        )
        .and(ReleaseReaper::new(state, runner_manager.clone()))
        .and(OAuthReaper::new(state))
        .and(
            crate::services::integration_events::IntegrationEventRecorder::new(
                crate::services::integration_events::IntegrationEvents::new(
                    state.db.clone(),
                    state.event_store.clone(),
                ),
                state.nats.clone(),
            ),
        )
        .and(IntentCoordinator::new(state));
        if let Some(collector) = state.protected_state_gc() {
            at_sigterm = at_sigterm.and(collector);
        }
        if state.secret_store.is_configured() {
            at_sigterm = at_sigterm.and(crate::secrets::rotator::SecretRotator::new(
                state.secret_store.clone(),
                Duration::from_secs(self.secrets_data_key_max_age_days * 24 * 60 * 60),
            ));
        }
        let overrides = forest_domain::releases::projection_settings::Overrides {
            generation: self
                .release_projection_generation
                .map(|value| i64::from(value.get())),
            activate: self.release_projection_activate,
            strong_reads: self.release_projection_strong_reads,
            disabled: self.release_projection_disabled,
        };
        use opentelemetry::metrics::MeterProvider as _;
        at_sigterm = at_sigterm.and(
            crate::infrastructure::runtime::release_intent_projection::ReleaseIntentProjection::new(
                state,
                overrides,
                meter
                    .as_ref()
                    .map(|provider| provider.meter("forest-server.projections")),
            ),
        );

        let mut after_drain = stage(grpc::GrpcServer {
            host: self.host,
            state: state.clone(),
            runner_manager,
            meter,
        })
        .and(ServeHttp {
            host: self.http_host,
            object_store: state.object_store.clone(),
            db: state.db.clone(),
            event_store: state.event_store.clone(),
        })
        .and(Checks {
            state: state.clone(),
            drain: drain.clone(),
        })
        .and(state.terraform_v1_server(self.terraform_host))
        .and(ReleaseJobWatchdog::new(state, self.release_jobs))
        .and(ReplicaHeartbeat::new(state.db.clone(), drain.clone()))
        .and(LifecycleDriver::new(drain.clone()))
        .and(TempDirCleanup::new(state.temp_cleanup.clone()));
        if let Some(ecs) = ecs {
            after_drain = after_drain.and(ecs);
        }

        if state.protected_state().is_some() {
            after_drain = after_drain.and(OutboxRelay::new(
                PgOutbox::new(state.db.clone()),
                MireAppend::event_store(state.event_store.clone()),
                EventTypes::new(StateFact::EVENT_TYPES),
            ));
        }

        staged_shutdown(drain, at_sigterm, after_drain)
    }
}
