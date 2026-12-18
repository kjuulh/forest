use anyhow::Context;
use forest_infrastructure::ports::{
    artifact_objects::ArtifactObjects,
    dns::{DnsResolver, HickoryResolver},
    object_store::ObjectStore,
};
use forest_persistence::repositories::{
    notifications::{Notifications, PgNotifications},
    release_health::{PgReleaseHealth, ReleaseHealth},
};
use mire::EventStore;
use sqlx::PgPool;
use tokio_util::task::TaskTracker;

mod approvals;
mod apps;
mod artifacts;
mod destinations;
mod environments;
mod event_sinks;
mod event_subscriptions;
mod events;
mod github_pr_observations;
mod notifications;
mod org_rules;
mod organisations;
mod policies;
mod policy_scripts;
mod projection_settings;
mod registry;
mod release_health;
mod release_pipelines;
mod release_signals;

pub(crate) use approvals::{ApprovalFeatures, ApprovalFeaturesState};
pub(crate) use apps::{AppFeatures, AppFeaturesState, AppsState};
pub use artifacts::StoredArtifactFilesState;
pub(crate) use artifacts::{ArtifactFeatures, ArtifactFeaturesState};
pub(crate) use destinations::{DestinationFeatures, DestinationsState, TempDirectoriesState};
pub use environments::{EnvironmentFeatures, EnvironmentFeaturesState};
pub use event_sinks::{EventSinkFeatures, EventSinkFeaturesState};
pub use event_subscriptions::{EventSubscriptionFeatures, EventSubscriptionFeaturesState};
pub(crate) use events::{EventFeatures, EventFeaturesState};
pub use github_pr_observations::GithubPrObservationScope;
pub use notifications::NotificationsState;
pub(crate) use notifications::{NotificationFeatures, NotificationFeaturesState};
pub(crate) use org_rules::{OrgRuleFeatures, OrgRuleFeaturesState, OrgRuleSetsState};
pub use organisations::{OrganisationDirectoryState, OrganisationFeatures};
pub(crate) use policies::{PolicyFeatures, PolicyFeaturesState};
pub use policy_scripts::{PolicyScriptFeatures, PolicyScriptFeaturesState};
pub(crate) use projection_settings::{
    PROJECTION_SETTINGS_AUTH, ProjectionSettingsFeatures, ProjectionSettingsFeaturesState,
};
pub(crate) use registry::{RegistryFeatures, RegistryFeaturesState};
pub(crate) use release_health::{ReleaseHealthFeatures, ReleaseHealthState};
pub(crate) use release_pipelines::{
    ReleasePipelineFeatures, ReleasePipelineFeaturesState, ReleasePipelinesState,
};
pub(crate) use release_signals::{ReleaseSignalFeatures, ReleaseSignalFeaturesState};

async fn connect_nats(url: &str) -> anyhow::Result<async_nats::Client> {
    if let Ok(creds) = std::env::var("NATS_CREDS") {
        tracing::info!("connecting to NATS with credentials file");
        let client = async_nats::ConnectOptions::with_credentials(&creds)
            .context("failed to parse NATS_CREDS")?
            .connect(url)
            .await?;
        return Ok(client);
    }

    if let Ok(seed) = std::env::var("NATS_NKEY_SEED") {
        tracing::info!("connecting to NATS with NKey auth");
        let client = async_nats::ConnectOptions::with_nkey(seed)
            .connect(url)
            .await?;
        return Ok(client);
    }

    if let (Ok(user), Ok(password)) = (std::env::var("NATS_USER"), std::env::var("NATS_PASSWORD")) {
        tracing::info!("connecting to NATS with user/password auth");
        let client = async_nats::ConnectOptions::with_user_and_password(user, password)
            .connect(url)
            .await?;
        return Ok(client);
    }

    if let Ok(token) = std::env::var("NATS_TOKEN") {
        tracing::info!("connecting to NATS with token auth");
        let client = async_nats::ConnectOptions::with_token(token)
            .connect(url)
            .await?;
        return Ok(client);
    }

    tracing::info!("connecting to NATS without auth");
    Ok(async_nats::connect(url).await?)
}

const MAX_CONCURRENT_VALIDATIONS: usize = 2;

#[derive(Clone)]
pub struct State {
    pub db: PgPool,
    notifications: Notifications,
    release_health: ReleaseHealth,
    artifact_objects: ArtifactObjects,
    pub nats: async_nats::Client,
    pub temp_cleanup: TaskTracker,
    pub event_store: EventStore,
    pub object_store: ObjectStore,
    pub dns_resolver: std::sync::Arc<dyn DnsResolver>,
    pub secret_store: crate::secrets::SecretStore,
    pub(crate) projections: crate::observability::projection_freshness::ProjectionRegistry,
    in_process_disabled: std::sync::Arc<std::sync::atomic::AtomicBool>,
    release_drain: std::sync::Arc<std::sync::OnceLock<crate::release_drain::ReleaseDrain>>,
    validation_slots: std::sync::Arc<tokio::sync::Semaphore>,

    pub config: Config,
}

#[derive(Clone)]
pub struct Config {
    pub external_host: String,
    pub terraform_external_host: String,
    pub terraform_operator_host: Option<String>,
    pub password_secret_key: String,
    pub access_token_secret_key: Vec<u8>,
    pub refresh_token_secret_key: Vec<u8>,

    pub terraform_state_signing_key: Option<Vec<u8>>,

    pub terraform_stale_lock_after: std::time::Duration,

    pub replica_gone_after: std::time::Duration,

    pub service_account_token_hash: Option<Vec<u8>>,

    pub github_pr_observation_scope: Option<GithubPrObservationScope>,

    /// SHA-256 of the token a remote runner must present to RegisterRunner.
    /// None refuses every registration, which leaves releases to the
    /// in-process executor.
    pub runner_token_hash: Option<Vec<u8>>,

    pub registration_email_domain_regex: Option<regex::Regex>,

    pub require_email_verification: bool,

    pub web_app_url: Option<String>,

    pub assertions: crate::assertions::AssertionSettings,

    pub password_hashing: PasswordHashing,

    /// None leaves the secret store off: its RPCs fail with FailedPrecondition.
    pub secret_keys: Option<crate::secrets::KeyConfig>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum PasswordHashing {
    #[default]
    Production,

    InsecureFastForTests,
}

impl PasswordHashing {
    pub(crate) fn params(self) -> argon2::Params {
        match self {
            Self::Production => argon2::Params::DEFAULT,
            Self::InsecureFastForTests => {
                argon2::Params::new(8, 1, 1, None).expect("argon2 floor is valid")
            }
        }
    }
}

pub fn validate_config(config: &Config) -> anyhow::Result<()> {
    anyhow::ensure!(
        config.github_pr_observation_scope.is_none() || config.service_account_token_hash.is_some(),
        "FOREST_GITHUB_PR_OBSERVATION_SCOPE requires the existing FOREST_SERVICE_ACCOUNT_API_KEY"
    );
    if let Some(origin) = &config.terraform_operator_host {
        let authority = origin
            .strip_suffix('/')
            .unwrap_or(origin)
            .strip_prefix("https://")
            .and_then(|host| host.parse::<http::uri::Authority>().ok());
        anyhow::ensure!(
            authority.is_some_and(|a| {
                !a.as_str().contains('@')
                    && rustls::pki_types::ServerName::try_from(a.host()).is_ok()
                    && (a.host() == a.as_str() || a.port_u16().is_some_and(|port| port != 0))
            }),
            "FOREST_TERRAFORM_V1_OPERATOR_HOST must be a bare HTTPS origin (https://host[:port])"
        );
    }
    if config.registration_email_domain_regex.is_some() && !config.require_email_verification {
        anyhow::bail!(
            "FOREST_REGISTRATION_EMAIL_DOMAIN_REGEX is set but \
             FOREST_REQUIRE_EMAIL_VERIFICATION is false; native registration \
             would let attackers claim emails they don't own"
        );
    }
    Ok(())
}

pub const SESSION_TIMEOUTS: [(&str, &str, &str); 3] = [
    ("statement_timeout", "DATABASE_STATEMENT_TIMEOUT", "5min"),
    ("lock_timeout", "DATABASE_LOCK_TIMEOUT", "1min"),
    (
        "idle_in_transaction_session_timeout",
        "DATABASE_IDLE_IN_TRANSACTION_TIMEOUT",
        "10min",
    ),
];

pub fn session_timeouts(
    env: impl Fn(&str) -> Option<String>,
) -> anyhow::Result<Vec<(&'static str, String)>> {
    SESSION_TIMEOUTS
        .iter()
        .map(|&(setting, var, default)| {
            let value = env(var)
                .map(|v| v.trim().to_string())
                .filter(|v| !v.is_empty())
                .unwrap_or_else(|| default.to_string());
            let digits = value.trim_end_matches(|c: char| c.is_ascii_alphabetic());
            let unit = &value[digits.len()..];
            anyhow::ensure!(
                !digits.is_empty()
                    && digits.chars().all(|c| c.is_ascii_digit())
                    && ["", "us", "ms", "s", "min", "h", "d"].contains(&unit),
                "{var} must be a whole Postgres duration such as 30s or 5min (0 turns it off), got {value:?}"
            );
            Ok((setting, value))
        })
        .collect()
}

pub fn session_connect_options(url: &str) -> anyhow::Result<sqlx::postgres::PgConnectOptions> {
    let base: sqlx::postgres::PgConnectOptions = url
        .parse()
        .context("DATABASE_URL is not a valid Postgres URL")?;
    Ok(base.options(session_timeouts(|var| std::env::var(var).ok())?))
}

async fn connect_and_migrate() -> anyhow::Result<PgPool> {
    let url = std::env::var("DATABASE_URL").context("failed to find DATABASE_URL in env")?;
    let max = std::env::var("DATABASE_MAX_CONNECTIONS")
        .ok()
        .and_then(|v| v.parse::<u32>().ok())
        .unwrap_or(10);
    let sessions = session_connect_options(&url)?;
    let base: sqlx::postgres::PgConnectOptions = url
        .parse()
        .context("DATABASE_URL is not a valid Postgres URL")?;

    let migrator = sqlx::postgres::PgPoolOptions::new()
        .max_connections(1)
        .connect_with(base)
        .await?;
    sqlx::migrate!("./migrations/").run(&migrator).await?;
    let (native_work, protected_state) =
        forest_persistence::repositories::release_intents::native_lane_blockers(&migrator)
            .await
            .context("check retired Terraform lane")?;
    anyhow::ensure!(
        !native_work,
        "drain native Terraform release intents and recover preview locks before upgrading Forest"
    );
    anyhow::ensure!(
        !protected_state,
        "recover protected Terraform state with the old Forest server before upgrading"
    );
    EventStore::new(migrator.clone())
        .migrate()
        .await
        .context("event store migration")?;
    migrator.close().await;

    Ok(sqlx::postgres::PgPoolOptions::new()
        .max_connections(max)
        .connect_with(sessions)
        .await?)
}

impl State {
    pub(crate) fn set_in_process_disabled(&self, disabled: bool) {
        self.in_process_disabled
            .store(disabled, std::sync::atomic::Ordering::SeqCst);
    }

    pub(crate) fn in_process_disabled(&self) -> bool {
        self.in_process_disabled
            .load(std::sync::atomic::Ordering::SeqCst)
    }

    pub(crate) fn set_release_drain(&self, drain: crate::release_drain::ReleaseDrain) {
        let _ = self.release_drain.set(drain);
    }

    pub(crate) fn release_drain(&self) -> Option<crate::release_drain::ReleaseDrain> {
        self.release_drain.get().cloned()
    }

    pub(crate) fn try_acquire_validation_slot(&self) -> Option<tokio::sync::OwnedSemaphorePermit> {
        self.validation_slots.clone().try_acquire_owned().ok()
    }

    pub async fn new(config: Config) -> anyhow::Result<Self> {
        let pool = connect_and_migrate().await?;
        let event_store = EventStore::new(pool.clone());

        let nats_url =
            std::env::var("NATS_URL").unwrap_or_else(|_| "nats://localhost:4222".to_string());
        let nats = connect_nats(&nats_url)
            .await
            .context("failed to connect to NATS")?;

        let object_store =
            ObjectStore::from_env().context("failed to initialize S3 object store")?;

        let dns_resolver: std::sync::Arc<dyn DnsResolver> = std::sync::Arc::new(
            HickoryResolver::from_system().context("failed to initialize DNS resolver")?,
        );

        let secret_store = crate::secrets::SecretStore::new(
            pool.clone(),
            event_store.clone(),
            config.secret_keys.clone(),
        );

        Ok(Self {
            db: pool.clone(),
            notifications: Notifications::new(PgNotifications::new(pool.clone())),
            release_health: ReleaseHealth::new(PgReleaseHealth::new(pool.clone())),
            artifact_objects: ArtifactObjects::new(object_store.clone()),
            nats,
            temp_cleanup: TaskTracker::new(),
            event_store,
            object_store,
            dns_resolver,
            secret_store,
            projections: Default::default(),
            in_process_disabled: Default::default(),
            release_drain: Default::default(),
            validation_slots: std::sync::Arc::new(tokio::sync::Semaphore::new(
                MAX_CONCURRENT_VALIDATIONS,
            )),
            config,
        })
    }

    pub async fn new_with_dns(
        config: Config,
        dns_resolver: std::sync::Arc<dyn DnsResolver>,
    ) -> anyhow::Result<Self> {
        let pool = connect_and_migrate().await?;
        Self::with_migrated_pool(config, dns_resolver, pool).await
    }

    /// Compose server services on an already migrated database, including isolated test databases.
    pub async fn with_migrated_pool(
        config: Config,
        dns_resolver: std::sync::Arc<dyn DnsResolver>,
        pool: PgPool,
    ) -> anyhow::Result<Self> {
        let event_store = EventStore::new(pool.clone());
        let nats_url =
            std::env::var("NATS_URL").unwrap_or_else(|_| "nats://localhost:4222".to_string());
        let nats = connect_nats(&nats_url)
            .await
            .context("failed to connect to NATS")?;

        let object_store =
            ObjectStore::from_env().context("failed to initialize S3 object store")?;

        let secret_store = crate::secrets::SecretStore::new(
            pool.clone(),
            event_store.clone(),
            config.secret_keys.clone(),
        );

        Ok(Self {
            db: pool.clone(),
            notifications: Notifications::new(PgNotifications::new(pool.clone())),
            release_health: ReleaseHealth::new(PgReleaseHealth::new(pool.clone())),
            artifact_objects: ArtifactObjects::new(object_store.clone()),
            nats,
            temp_cleanup: TaskTracker::new(),
            event_store,
            object_store,
            dns_resolver,
            secret_store,
            projections: Default::default(),
            in_process_disabled: Default::default(),
            release_drain: Default::default(),
            validation_slots: std::sync::Arc::new(tokio::sync::Semaphore::new(
                MAX_CONCURRENT_VALIDATIONS,
            )),
            config,
        })
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    pub(crate) fn base_config() -> Config {
        Config {
            external_host: "http://localhost:0".into(),
            terraform_external_host: "http://localhost:0".into(),
            terraform_operator_host: None,
            password_secret_key: "test-password-secret-key-32chars".into(),
            access_token_secret_key: b"test-access-token-secret-key-32b".to_vec(),
            terraform_state_signing_key: None,
            terraform_stale_lock_after:
                crate::destinations::terraform_locks::DEFAULT_STALE_LOCK_AFTER,
            replica_gone_after: crate::replicas::DEFAULT_GONE_AFTER,
            refresh_token_secret_key: b"test-refresh-token-secret-key32b".to_vec(),
            service_account_token_hash: None,
            github_pr_observation_scope: None,
            runner_token_hash: None,
            registration_email_domain_regex: None,
            require_email_verification: false,
            web_app_url: None,
            assertions: Default::default(),
            password_hashing: PasswordHashing::InsecureFastForTests,
            secret_keys: None,
        }
    }

    #[test]
    fn github_pr_observation_opt_in_needs_the_existing_service_account() {
        let mut config = base_config();
        config.github_pr_observation_scope = Some("understory:7:47:59".parse().unwrap());
        let err = validate_config(&config).unwrap_err().to_string();
        assert!(err.contains("FOREST_GITHUB_PR_OBSERVATION_SCOPE"));
        assert!(err.contains("FOREST_SERVICE_ACCOUNT_API_KEY"));
    }

    #[test]
    fn the_operator_origin_cannot_carry_credentials_or_redirect_state_paths() {
        let mut config = base_config();
        for host in ["https://state.example", "https://state.example:8443/"] {
            config.terraform_operator_host = Some(host.into());
            validate_config(&config).unwrap();
        }
        for host in [
            "",
            "http://state.example",
            "https://",
            "https://user:secret@state.example",
            "https://@state.example",
            "https://state.example:99999",
            "https://state.example/state",
            "https://state.example/..",
            "https://state.example//",
            "https://state.example?query",
            "https://state.example#fragment",
            "https://state.example\\other",
        ] {
            config.terraform_operator_host = Some(host.into());
            let err = validate_config(&config).unwrap_err().to_string();
            assert!(err.contains("FOREST_TERRAFORM_V1_OPERATOR_HOST"));
            assert!(!err.contains("secret"));
        }
    }

    #[test]
    fn unrestricted_passes_regardless_of_verification_flag() {
        let mut c = base_config();
        c.require_email_verification = false;
        assert!(validate_config(&c).is_ok());
        c.require_email_verification = true;
        assert!(validate_config(&c).is_ok());
    }

    #[test]
    fn domain_regex_without_verification_fails() {
        let mut c = base_config();
        c.registration_email_domain_regex = Some(regex::Regex::new(r"@understory\.io$").unwrap());
        c.require_email_verification = false;
        let err = validate_config(&c).unwrap_err().to_string();
        assert!(err.contains("FOREST_REQUIRE_EMAIL_VERIFICATION"));
    }

    #[test]
    fn domain_regex_with_verification_passes() {
        let mut c = base_config();
        c.registration_email_domain_regex = Some(regex::Regex::new(r"@understory\.io$").unwrap());
        c.require_email_verification = true;
        assert!(validate_config(&c).is_ok());
    }

    fn env(pairs: &[(&str, &str)]) -> impl Fn(&str) -> Option<String> {
        let pairs: Vec<(String, String)> = pairs
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect();
        move |var| pairs.iter().find(|(k, _)| k == var).map(|(_, v)| v.clone())
    }

    #[test]
    fn session_timeouts_default_when_unset() {
        let timeouts = session_timeouts(env(&[])).unwrap();
        assert_eq!(
            timeouts,
            vec![
                ("statement_timeout", "5min".to_string()),
                ("lock_timeout", "1min".to_string()),
                ("idle_in_transaction_session_timeout", "10min".to_string()),
            ]
        );
    }

    #[test]
    fn session_timeouts_take_overrides_and_zero_turns_one_off() {
        let timeouts = session_timeouts(env(&[
            ("DATABASE_STATEMENT_TIMEOUT", "30s"),
            ("DATABASE_LOCK_TIMEOUT", "0"),
            ("DATABASE_IDLE_IN_TRANSACTION_TIMEOUT", "2500ms"),
        ]))
        .unwrap();
        assert_eq!(timeouts[0].1, "30s");
        assert_eq!(timeouts[1].1, "0");
        assert_eq!(timeouts[2].1, "2500ms");
        assert!(session_timeouts(env(&[("DATABASE_LOCK_TIMEOUT", "500us")])).is_ok());
    }

    #[test]
    fn session_timeouts_refuse_a_value_postgres_would_not_parse() {
        for bad in ["thirty", "30 s", "-5s", "5weeks", "s"] {
            let err = session_timeouts(env(&[("DATABASE_LOCK_TIMEOUT", bad)]))
                .unwrap_err()
                .to_string();
            assert!(err.contains("DATABASE_LOCK_TIMEOUT"), "{bad}: {err}");
        }
    }
}

use crate::grpc::authorize::ServerAuthorizer;
use crate::services::event_bus::{EventBus, EventBusState, EventPayload};
use forest_features::{
    CreateTrigger, DeleteTrigger, EvaluateTriggers, ListTriggers, UpdateTrigger,
};
use forest_infrastructure::{
    ports::org_events::{OrgEvent, OrgEventPort, OrgEvents},
    runtime::authorize::Authorizer,
};
use forest_persistence::repositories::{
    projects::{PgProjects, Projects},
    triggers::{PgTriggers, Triggers},
};
use forest_pipeline::CommandPipeline;

/// The five handlers, as the gRPC impl and the acceptance tests hold them.
#[derive(Clone)]
pub struct TriggerFeatures {
    pub create: CreateTrigger,
    pub update: UpdateTrigger,
    pub delete: DeleteTrigger,
    pub list: ListTriggers,
    pub evaluate: EvaluateTriggers,
}

pub trait TriggerFeaturesState {
    fn trigger_features(&self) -> TriggerFeatures;
}

impl TriggerFeaturesState for State {
    fn trigger_features(&self) -> TriggerFeatures {
        let auth = Authorizer::new(ServerAuthorizer::new(self.db.clone()));
        let projects = Projects::new(PgProjects::new(self.db.clone()));
        let triggers = Triggers::new(PgTriggers::new(self.db.clone()));
        let pipeline = CommandPipeline::new(self.event_store.clone());
        let events = OrgEvents::new(EventBusOrgEvents(self.event_bus()));
        let rule_sets = self.org_rule_sets();
        TriggerFeatures {
            create: CreateTrigger::new(
                pipeline.clone(),
                projects.clone(),
                triggers.clone(),
                events.clone(),
                auth.clone(),
            ),
            update: UpdateTrigger::new(
                pipeline.clone(),
                projects.clone(),
                triggers.clone(),
                events.clone(),
                rule_sets.clone(),
                auth.clone(),
            ),
            delete: DeleteTrigger::new(pipeline, projects.clone(), events, rule_sets, auth.clone()),
            list: ListTriggers::new(projects, triggers.clone(), auth),
            evaluate: EvaluateTriggers::new(triggers),
        }
    }
}

/// The organisation event log, as `services/event_bus.rs` holds it: the row and the NATS nudge stay
/// there, including the decision to log a failed write rather than raise it.
struct EventBusOrgEvents(EventBus);

#[async_trait::async_trait]
impl OrgEventPort for EventBusOrgEvents {
    async fn emit(&self, event: OrgEvent) {
        self.0
            .emit(EventPayload {
                organisation: event.organisation,
                project: event.project,
                resource_type: event.resource_type,
                action: event.action,
                resource_id: event.resource_id,
                metadata: event.metadata,
            })
            .await;
    }
}
