use std::net::SocketAddr;
use std::sync::{LazyLock, OnceLock};

use forest_grpc_interface::artifact_service_client::ArtifactServiceClient;
use forest_grpc_interface::destination_service_client::DestinationServiceClient;
use forest_grpc_interface::environment_service_client::EnvironmentServiceClient;
use forest_grpc_interface::notification_service_client::NotificationServiceClient;
use forest_grpc_interface::o_auth_apps_service_client::OAuthAppsServiceClient;
use forest_grpc_interface::organisation_service_client::OrganisationServiceClient;
use forest_grpc_interface::registry_service_client::RegistryServiceClient;
use forest_grpc_interface::release_pipeline_service_client::ReleasePipelineServiceClient;
use forest_grpc_interface::release_service_client::ReleaseServiceClient;
use forest_grpc_interface::terraform_state_service_client::TerraformStateServiceClient;
use forest_grpc_interface::users_service_client::UsersServiceClient;
use tonic::transport::Channel;
use tracing_subscriber::fmt::writer::{MakeWriterExt, TestWriter};

#[derive(Clone)]
pub struct Fixture {
    pub channel: Channel,
    pub rpc_addr: SocketAddr,
    pub db: sqlx::PgPool,
    pub dns: std::sync::Arc<forest_server::dns::MockDnsResolver>,

    pub state: forest_server::State,
}

impl Fixture {
    pub fn users(&self) -> UsersServiceClient<Channel> {
        UsersServiceClient::new(self.channel.clone())
    }

    pub fn artifacts(&self) -> ArtifactServiceClient<Channel> {
        ArtifactServiceClient::new(self.channel.clone())
    }

    pub fn releases(&self) -> ReleaseServiceClient<Channel> {
        ReleaseServiceClient::new(self.channel.clone())
    }

    pub fn organisations(&self) -> OrganisationServiceClient<Channel> {
        OrganisationServiceClient::new(self.channel.clone())
    }

    pub fn oauth_apps(&self) -> OAuthAppsServiceClient<Channel> {
        OAuthAppsServiceClient::new(self.channel.clone())
    }

    pub fn destinations(&self) -> DestinationServiceClient<Channel> {
        DestinationServiceClient::new(self.channel.clone())
    }

    pub fn release_pipelines(&self) -> ReleasePipelineServiceClient<Channel> {
        ReleasePipelineServiceClient::new(self.channel.clone())
    }

    pub fn environments(&self) -> EnvironmentServiceClient<Channel> {
        EnvironmentServiceClient::new(self.channel.clone())
    }

    pub fn notifications(&self) -> NotificationServiceClient<Channel> {
        NotificationServiceClient::new(self.channel.clone())
    }

    pub fn terraform_state(&self) -> TerraformStateServiceClient<Channel> {
        TerraformStateServiceClient::new(self.channel.clone())
    }

    pub fn registry(&self) -> RegistryServiceClient<Channel> {
        RegistryServiceClient::new(self.channel.clone())
    }
}

static FIXTURE_RUNTIME: LazyLock<tokio::runtime::Runtime> = LazyLock::new(|| {
    tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .expect("build fixture runtime")
});

static FIXTURE: OnceLock<Fixture> = OnceLock::new();
static RESTRICTED_FIXTURE: OnceLock<Fixture> = OnceLock::new();

pub(crate) fn base_test_config() -> forest_server::Config {
    forest_server::Config {
        external_host: "http://localhost:0".into(),
        terraform_external_host: "http://localhost:0".into(),
        terraform_operator_host: None,
        native_routes: Default::default(),
        password_secret_key: "test-password-secret-key-32chars".into(),
        access_token_secret_key: b"test-access-token-secret-key-32b".to_vec(),
        refresh_token_secret_key: b"test-refresh-token-secret-key32b".to_vec(),
        terraform_state_signing_key: None,
        protected_state_enabled: false,
        protected_state_gc_enabled: false,
        terraform_stale_lock_after:
            forest_server::destinations::terraform_locks::DEFAULT_STALE_LOCK_AFTER,
        replica_gone_after: forest_server::replicas::DEFAULT_GONE_AFTER,
        service_account_token_hash: None,
        github_pr_observation_scope: None,
        runner_token_hash: Some(
            <sha2::Sha256 as sha2::Digest>::digest(RUNNER_TOKEN.as_bytes()).to_vec(),
        ),
        registration_email_domain_regex: None,
        require_email_verification: false,
        web_app_url: Some("http://forage.test.invalid".into()),
        assertions: Default::default(),
        password_hashing: forest_server::PasswordHashing::InsecureFastForTests,
        secret_keys: Some(forest_server::secrets::KeyConfig::Local {
            master_key: zeroize::Zeroizing::new(vec![42u8; 32]),
        }),
    }
}

fn bring_up(mut config: forest_server::Config) -> Fixture {
    tokio::task::block_in_place(|| {
        FIXTURE_RUNTIME.block_on(async move {
            dotenvy::dotenv().ok();

            let terraform_listener = tokio::net::TcpListener::bind("127.0.0.1:0")
                .await
                .expect("bind the terraform state backend");
            config.terraform_external_host = format!(
                "http://{}",
                terraform_listener
                    .local_addr()
                    .expect("terraform backend addr")
            );

            // Fixture runtime workers outlive their libtest stdout capture.
            // Only the redacted secret-store diagnostic bypasses test capture.
            let writer = std::io::stderr
                .with_filter(|meta| meta.target() == "forest_server::secret_store_failure")
                .or_else(TestWriter::new());
            let _ = tracing_subscriber::fmt()
                .with_env_filter(tracing_subscriber::EnvFilter::from_default_env())
                .with_writer(writer)
                .try_init();

            let mock_dns = std::sync::Arc::new(forest_server::dns::MockDnsResolver::new());
            let state = forest_server::State::new_with_dns(config, mock_dns.clone())
                .await
                .expect("failed to create state (is DATABASE_URL or TEST_DATABASE_URL set?)");

            serve_fixture(state, mock_dns, terraform_listener, true).await
        })
    })
}

async fn serve_fixture(
    state: forest_server::State,
    dns: std::sync::Arc<forest_server::dns::MockDnsResolver>,
    terraform_listener: tokio::net::TcpListener,
    run_scheduler: bool,
) -> Fixture {
    let router = forest_server::destinations::terraformv1::TerraformV1Server::router(state.clone());
    tokio::spawn(async move {
        axum::serve(terraform_listener, router).await.ok();
    });

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind to random port");
    let addr = listener.local_addr().expect("get local addr");
    drop(listener);
    let runner_manager = forest_server::runner_manager::RunnerManager::new();
    let cancel = tokio_util::sync::CancellationToken::new();
    let grpc = forest_server::grpc::GrpcServer {
        host: addr,
        state: state.clone(),
        runner_manager: runner_manager.clone(),
        meter: None,
    };
    tokio::spawn({
        let cancel = cancel.clone();
        async move { grpc.serve(cancel).await.ok() }
    });
    if run_scheduler {
        let state = state.clone();
        tokio::spawn(async move {
            use notmad::Component;
            let sched = forest_server::scheduler::Scheduler::new(
                &state,
                runner_manager,
                false,
                forest_server::release_drain::ReleaseDrain::new(
                    forest_server::release_drain::DEFAULT_DRAIN_TIMEOUT,
                ),
            );
            sched.run(cancel).await.ok();
        });
    }

    probe_grpc(addr).await;
    let channel = Channel::from_shared(format!("http://{}", addr))
        .expect("valid uri")
        .connect()
        .await
        .expect("connect to grpc server");
    Fixture {
        channel,
        rpc_addr: addr,
        db: state.db.clone(),
        dns,
        state,
    }
}

pub async fn fixture_without_scheduler(db: sqlx::PgPool) -> anyhow::Result<Fixture> {
    isolated_fixture(db, None).await
}

pub async fn isolated_fixture(
    db: sqlx::PgPool,
    routes: Option<forest_domain::native_route::Catalog>,
) -> anyhow::Result<Fixture> {
    let mut state = FIXTURE_RUNTIME.spawn(fixture()).await??.state;
    if let Some(routes) = routes {
        use sha2::Digest;
        state.config.native_routes = routes;
        state.config.service_account_token_hash =
            Some(sha2::Sha256::digest(RESTRICTED_FIXTURE_SERVICE_ACCOUNT_KEY.as_bytes()).to_vec());
    }
    let dns = std::sync::Arc::new(forest_server::dns::MockDnsResolver::new());
    state.dns_resolver = dns.clone();
    state.db = db.clone();
    state.event_store = mire::EventStore::new(db.clone());
    state.event_store.migrate().await?;
    state.secret_store = forest_server::secrets::SecretStore::new(
        db,
        state.event_store.clone(),
        state.config.secret_keys.clone(),
    );
    let terraform_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    state.config.terraform_external_host = format!("http://{}", terraform_listener.local_addr()?);
    Ok(serve_fixture(state, dns, terraform_listener, false).await)
}

pub fn fixture_with_operator_host(host: &str) -> Fixture {
    let mut config = base_test_config();
    config.terraform_operator_host = Some(host.into());
    scoped_to_this_test(&bring_up(config))
}

pub async fn fixture() -> anyhow::Result<Fixture> {
    let fixture = FIXTURE.get_or_init(|| bring_up(base_test_config()));
    Ok(scoped_to_this_test(fixture))
}

fn scoped_to_this_test(base: &Fixture) -> Fixture {
    let url = std::env::var("DATABASE_URL").expect("DATABASE_URL");
    let db = sqlx::postgres::PgPoolOptions::new()
        .min_connections(0)
        .max_connections(4)
        .connect_lazy_with(
            forest_server::session_connect_options(&url).expect("per-test session options"),
        );

    let mut state = base.state.clone();
    state.db = db.clone();
    state.event_store = mire::EventStore::new(db.clone());

    Fixture {
        channel: base.channel.clone(),
        rpc_addr: base.rpc_addr,
        db,
        dns: base.dns.clone(),
        state,
    }
}

pub const RUNNER_TOKEN: &str = "test-runner-token";

pub const RESTRICTED_FIXTURE_SERVICE_ACCOUNT_KEY: &str = "test-service-account-key";

pub async fn restricted_fixture() -> anyhow::Result<Fixture> {
    let fixture = RESTRICTED_FIXTURE.get_or_init(|| {
        use sha2::Digest;
        let mut config = base_test_config();
        config.registration_email_domain_regex =
            Some(regex::Regex::new(r"@understory\.io$").unwrap());
        config.require_email_verification = true;
        config.service_account_token_hash =
            Some(sha2::Sha256::digest(RESTRICTED_FIXTURE_SERVICE_ACCOUNT_KEY.as_bytes()).to_vec());
        bring_up(config)
    });
    Ok(scoped_to_this_test(fixture))
}

pub async fn mark_email_verified(
    db: &sqlx::PgPool,
    user_id: uuid::Uuid,
    email: &str,
) -> anyhow::Result<()> {
    sqlx::query!(
        r#"UPDATE user_emails SET verified = true WHERE user_id = $1 AND email = $2"#,
        user_id,
        email,
    )
    .execute(db)
    .await?;
    Ok(())
}

async fn probe_grpc(addr: SocketAddr) {
    for i in 0..40 {
        let result = tokio::time::timeout(
            std::time::Duration::from_millis(200),
            Channel::from_shared(format!("http://{}", addr))
                .unwrap()
                .connect(),
        )
        .await;

        match result {
            Ok(Ok(_)) => {
                eprintln!("grpc server ready at {addr}");
                return;
            }
            _ => {
                eprintln!("waiting for grpc server... attempt {}", i + 1);
                tokio::time::sleep(std::time::Duration::from_millis(100)).await;
            }
        }
    }

    panic!("failed to connect to grpc server at {addr}");
}
