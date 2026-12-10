use anyhow::Context;
use mire::EventStore;
use sqlx::PgPool;
use tokio_util::task::TaskTracker;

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

#[derive(Clone)]
pub struct State {
    pub db: PgPool,
    pub nats: async_nats::Client,
    pub temp_cleanup: TaskTracker,
    pub event_store: EventStore,
    pub object_store: crate::object_store::ObjectStore,
    pub dns_resolver: std::sync::Arc<dyn crate::dns::DnsResolver>,
    pub secret_store: crate::secrets::SecretStore,

    pub config: Config,
}

#[derive(Clone)]
pub struct Config {
    pub external_host: String,
    pub terraform_external_host: String,
    pub password_secret_key: String,
    pub access_token_secret_key: Vec<u8>,
    pub refresh_token_secret_key: Vec<u8>,

    pub terraform_state_signing_key: Option<Vec<u8>>,

    pub terraform_stale_lock_after: std::time::Duration,

    pub replica_gone_after: std::time::Duration,

    pub service_account_token_hash: Option<Vec<u8>>,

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
    if config.registration_email_domain_regex.is_some() && !config.require_email_verification {
        anyhow::bail!(
            "FOREST_REGISTRATION_EMAIL_DOMAIN_REGEX is set but \
             FOREST_REQUIRE_EMAIL_VERIFICATION is false; native registration \
             would let attackers claim emails they don't own"
        );
    }
    Ok(())
}

async fn connect_pool() -> anyhow::Result<sqlx::PgPool> {
    let url = std::env::var("DATABASE_URL").context("failed to find DATABASE_URL in env")?;
    let max = std::env::var("DATABASE_MAX_CONNECTIONS")
        .ok()
        .and_then(|v| v.parse::<u32>().ok())
        .unwrap_or(10);

    Ok(sqlx::postgres::PgPoolOptions::new()
        .max_connections(max)
        .connect(&url)
        .await?)
}

impl State {
    pub fn event_sinks(&self) -> crate::event_sinks::EventSinkStore {
        crate::event_sinks::EventSinkStore::new(
            self.db.clone(),
            self.event_store.clone(),
            self.secret_store.clone(),
        )
    }

    pub async fn new(config: Config) -> anyhow::Result<Self> {
        let pool = connect_pool().await?;

        sqlx::migrate!("./migrations/").run(&pool).await?;

        let event_store = EventStore::new(pool.clone());
        event_store
            .migrate()
            .await
            .context("event store migration")?;

        let nats_url =
            std::env::var("NATS_URL").unwrap_or_else(|_| "nats://localhost:4222".to_string());
        let nats = connect_nats(&nats_url)
            .await
            .context("failed to connect to NATS")?;

        let object_store = crate::object_store::ObjectStore::from_env()
            .context("failed to initialize S3 object store")?;

        let dns_resolver: std::sync::Arc<dyn crate::dns::DnsResolver> = std::sync::Arc::new(
            crate::dns::HickoryResolver::from_system()
                .context("failed to initialize DNS resolver")?,
        );

        let secret_store = crate::secrets::SecretStore::new(
            pool.clone(),
            event_store.clone(),
            config.secret_keys.clone(),
        );

        Ok(Self {
            db: pool.clone(),
            nats,
            temp_cleanup: TaskTracker::new(),
            event_store,
            object_store,
            dns_resolver,
            secret_store,
            config,
        })
    }

    pub async fn new_with_dns(
        config: Config,
        dns_resolver: std::sync::Arc<dyn crate::dns::DnsResolver>,
    ) -> anyhow::Result<Self> {
        let pool = connect_pool().await?;

        sqlx::migrate!("./migrations/").run(&pool).await?;

        let event_store = EventStore::new(pool.clone());
        event_store
            .migrate()
            .await
            .context("event store migration")?;

        let nats_url =
            std::env::var("NATS_URL").unwrap_or_else(|_| "nats://localhost:4222".to_string());
        let nats = connect_nats(&nats_url)
            .await
            .context("failed to connect to NATS")?;

        let object_store = crate::object_store::ObjectStore::from_env()
            .context("failed to initialize S3 object store")?;

        let secret_store = crate::secrets::SecretStore::new(
            pool.clone(),
            event_store.clone(),
            config.secret_keys.clone(),
        );

        Ok(Self {
            db: pool.clone(),
            nats,
            temp_cleanup: TaskTracker::new(),
            event_store,
            object_store,
            dns_resolver,
            secret_store,
            config,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn base_config() -> Config {
        Config {
            external_host: "http://localhost:0".into(),
            terraform_external_host: "http://localhost:0".into(),
            password_secret_key: "test-password-secret-key-32chars".into(),
            access_token_secret_key: b"test-access-token-secret-key-32b".to_vec(),
            terraform_state_signing_key: None,
            terraform_stale_lock_after:
                crate::destinations::terraform_locks::DEFAULT_STALE_LOCK_AFTER,
            replica_gone_after: crate::replicas::DEFAULT_GONE_AFTER,
            refresh_token_secret_key: b"test-refresh-token-secret-key32b".to_vec(),
            service_account_token_hash: None,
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
}
