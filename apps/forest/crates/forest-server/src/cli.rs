use anyhow::Context;
use base64::{Engine, prelude::BASE64_STANDARD};
use clap::{Parser, Subcommand};
use sha2::Digest;

use crate::{
    Config,
    state::{State, validate_config},
};

pub mod serve;
use serve::*;

mod admin;
use admin::*;

#[derive(Parser)]
#[command(author, version, about, long_about = None, subcommand_required = true)]
struct Command {
    #[command(subcommand)]
    command: Commands,

    #[arg(long, env = "EXTERNAL_HOST")]
    external_host: String,

    #[arg(long, env = "FOREST_TERRAFORM_V1_EXTERNAL_HOST")]
    terraform_external_host: String,

    /// Private HTTPS origin for `forest state env`. Runners keep the external host.
    #[arg(long, env = "FOREST_TERRAFORM_V1_OPERATOR_HOST")]
    terraform_operator_host: Option<String>,

    /// Read-only operator catalog of protected native routes and verified builds.
    #[arg(long, env = "FOREST_NATIVE_ROUTES")]
    native_routes: Option<std::path::PathBuf>,

    #[arg(long, env = "PASSWORD_SECRET_KEY")]
    password_secret_key: String,

    #[arg(long, env = "ACCESS_TOKEN_SECRET_KEY")]
    access_token_secret_key: String,

    #[arg(long, env = "REFRESH_TOKEN_SECRET_KEY")]
    refresh_token_secret_key: String,

    /// Base64 secret (at least 32 bytes) that signs terraform@1 state
    /// credentials. Optional: unset falls back to a key derived from
    /// ACCESS_TOKEN_SECRET_KEY, with a warning. Rotating it revokes every
    /// outstanding state credential, including those of runs in flight.
    #[arg(
        long,
        env = "FOREST_TERRAFORM_STATE_SIGNING_KEY",
        hide_env_values = true
    )]
    terraform_state_signing_key: Option<String>,

    /// Accept hints from Forage's verified GitHub webhooks for one registered organisation:
    /// <organisation>:<installation-id>:<repository-id>:<pr-number>. Off when unset.
    #[arg(long, env = "FOREST_GITHUB_PR_OBSERVATION_SCOPE")]
    github_pr_observation_scope: Option<crate::state::GithubPrObservationScope>,

    /// Permit encrypted state for explicitly attested bindings with an installed provider.
    #[arg(long, env = "FOREST_PROTECTED_STATE_ENABLED", default_value_t = false)]
    protected_state_enabled: bool,

    /// Fixture-only destructive collection. Do not enable until ENV-7 can prove abandonment after restore.
    #[arg(
        long,
        env = "FOREST_PROTECTED_STATE_GC_ENABLED",
        default_value_t = false
    )]
    protected_state_gc_enabled: bool,

    #[arg(
        long,
        env = "FOREST_TERRAFORM_STALE_LOCK_MINUTES",
        default_value_t = 15,
        help = "Minutes a terraform state lock must be held before a release may break it, \
                when its owning release has ended or its owner is unknown and nothing else \
                runs on the destination"
    )]
    terraform_stale_lock_minutes: u64,

    #[arg(
        long,
        env = "FOREST_REPLICA_GONE_SECS",
        default_value_t = 1200,
        help = "Seconds without a heartbeat after which a forest-server replica that did not shut \
                down cleanly counts as gone, so the terraform state locks its finished releases \
                left can be cleared (minimum 120)"
    )]
    replica_gone_secs: u64,

    /// Base64 secret (at least 32 bytes) that seeds the Ed25519 key signing
    /// assertions. Optional: unset derives it from ACCESS_TOKEN_SECRET_KEY.
    #[arg(long, env = "FOREST_ASSERTION_SIGNING_KEY", hide_env_values = true)]
    assertion_signing_key: Option<String>,

    /// AWS KMS key (id, ARN or alias) that wraps organisation secrets' data
    /// keys. Preferred over FOREST_SECRETS_MASTER_KEY; set at most one.
    #[arg(long, env = "FOREST_SECRETS_KMS_KEY_ID")]
    secrets_kms_key_id: Option<String>,

    /// Base64 of exactly 32 random bytes that wraps organisation secrets'
    /// data keys, for servers without KMS. Losing it loses every secret.
    #[arg(long, env = "FOREST_SECRETS_MASTER_KEY", hide_env_values = true)]
    secrets_master_key: Option<String>,

    #[arg(
        long,
        env = "FOREST_ASSERTION_ISSUER",
        help = "The iss claim of issued assertions; defaults to FOREST_WEB_APP_URL"
    )]
    assertion_issuer: Option<String>,

    #[arg(
        long,
        env = "FOREST_ASSERTION_AUDIENCE_PREFIXES",
        value_delimiter = ',',
        default_values_t = crate::assertions::DEFAULT_AUDIENCE_PREFIXES.iter().map(|p| p.to_string()),
        help = "Audiences forest issues assertions for must start with one of these"
    )]
    assertion_audience_prefixes: Vec<String>,
}

#[derive(Subcommand)]
enum Commands {
    Serve(ServeCommand),
    Admin(AdminCommand),
}

impl Commands {
    async fn execute(
        &self,
        state: &State,
        meter: Option<opentelemetry_sdk::metrics::SdkMeterProvider>,
    ) -> anyhow::Result<()> {
        match self {
            Commands::Serve(cmd) => cmd.execute(state, meter).await,
            Commands::Admin(cmd) => cmd.execute(state).await,
        }
    }
}

pub async fn execute(
    meter: Option<opentelemetry_sdk::metrics::SdkMeterProvider>,
) -> anyhow::Result<()> {
    let cli = Command::parse();
    tracing::debug!("starting cli");

    if cli.password_secret_key.len() != 32 {
        anyhow::bail!(
            "password-secret-key must be exactly 32 characters long is ({})",
            cli.password_secret_key.len()
        )
    }

    let registration_email_domain_regex = std::env::var("FOREST_REGISTRATION_EMAIL_DOMAIN_REGEX")
        .ok()
        .filter(|v| !v.is_empty())
        .map(|pattern| {
            let compiled = regex::Regex::new(&pattern).with_context(|| {
                format!("FOREST_REGISTRATION_EMAIL_DOMAIN_REGEX is not a valid regex: {pattern:?}")
            })?;
            tracing::info!(
                pattern = %compiled.as_str(),
                "registration email-domain restriction active"
            );
            Ok::<_, anyhow::Error>(compiled)
        })
        .transpose()?;

    let require_email_verification = std::env::var("FOREST_REQUIRE_EMAIL_VERIFICATION")
        .map(|v| matches!(v.as_str(), "1" | "true" | "TRUE" | "True"))
        .unwrap_or(false);

    let config = Config {
        external_host: cli.external_host.clone(),
        terraform_external_host: cli.terraform_external_host.clone(),
        terraform_operator_host: cli.terraform_operator_host,
        native_routes: cli
            .native_routes
            .map(|path| {
                let bytes = std::fs::read(path).context("read FOREST_NATIVE_ROUTES")?;
                forest_domain::native_route::Catalog::load(
                    &bytes,
                    forest_infrastructure::ports::terraform::reader::check_activation,
                )
                .context("validate FOREST_NATIVE_ROUTES and independent intake clearance")
            })
            .transpose()?
            .unwrap_or_default(),
        protected_state_enabled: cli.protected_state_enabled,
        protected_state_gc_enabled: cli.protected_state_gc_enabled,

        password_secret_key: cli.password_secret_key,
        refresh_token_secret_key: BASE64_STANDARD
            .decode(cli.refresh_token_secret_key)
            .context("refresh token secret was not base64")?,
        access_token_secret_key: BASE64_STANDARD
            .decode(cli.access_token_secret_key)
            .context("access token secret was not base64")?,

        terraform_state_signing_key: match cli.terraform_state_signing_key.as_deref() {
            Some(key) if !key.is_empty() => {
                let key = BASE64_STANDARD
                    .decode(key)
                    .context("FOREST_TERRAFORM_STATE_SIGNING_KEY was not base64")?;
                anyhow::ensure!(
                    key.len() >= 32,
                    "FOREST_TERRAFORM_STATE_SIGNING_KEY must decode to at least 32 bytes, got {}",
                    key.len()
                );
                Some(key)
            }
            _ => {
                tracing::warn!(
                    "FOREST_TERRAFORM_STATE_SIGNING_KEY is not set; terraform state credentials \
                     are signed with a key derived from ACCESS_TOKEN_SECRET_KEY, so rotating that \
                     secret also revokes them. Set a dedicated key."
                );
                None
            }
        },

        terraform_stale_lock_after: std::time::Duration::from_secs(
            cli.terraform_stale_lock_minutes.saturating_mul(60),
        ),

        replica_gone_after: std::time::Duration::from_secs(cli.replica_gone_secs)
            .max(crate::replicas::MIN_GONE_AFTER),

        service_account_token_hash: std::env::var("FOREST_SERVICE_ACCOUNT_API_KEY")
            .ok()
            .filter(|v| !v.is_empty())
            .map(|key| {
                tracing::info!("service account API key configured");
                sha2::Sha256::digest(key.as_bytes()).to_vec()
            }),

        github_pr_observation_scope: cli.github_pr_observation_scope,

        runner_token_hash: std::env::var("FOREST_RUNNER_TOKEN")
            .ok()
            .filter(|v| !v.is_empty())
            .map(|token| {
                tracing::info!("runner token configured; remote runners may register");
                sha2::Sha256::digest(token.as_bytes()).to_vec()
            }),

        registration_email_domain_regex,
        require_email_verification,

        web_app_url: std::env::var("FOREST_WEB_APP_URL")
            .ok()
            .filter(|v| !v.is_empty())
            .map(|v| v.trim_end_matches('/').to_string()),

        assertions: crate::assertions::AssertionSettings {
            signing_key: decode_assertion_signing_key(cli.assertion_signing_key.as_deref())?,
            issuer: cli
                .assertion_issuer
                .filter(|v| !v.is_empty())
                .map(|v| v.trim_end_matches('/').to_string()),
            audience_prefixes: audience_prefixes(cli.assertion_audience_prefixes)?,
        },

        password_hashing: crate::state::PasswordHashing::Production,

        secret_keys: secret_keys(
            cli.secrets_kms_key_id.as_deref(),
            cli.secrets_master_key.as_deref(),
        )?,
    };

    validate_config(&config)?;

    let state = State::new(config).await?;

    cli.command.execute(&state, meter).await?;

    Ok(())
}

fn secret_keys(
    kms_key_id: Option<&str>,
    master_key: Option<&str>,
) -> anyhow::Result<Option<crate::secrets::KeyConfig>> {
    use crate::secrets::KeyConfig;
    let kms_key_id = kms_key_id.filter(|v| !v.is_empty());
    let master_key = master_key.filter(|v| !v.is_empty());
    match (kms_key_id, master_key) {
        (Some(_), Some(_)) => {
            anyhow::bail!("set FOREST_SECRETS_KMS_KEY_ID or FOREST_SECRETS_MASTER_KEY, not both")
        }
        (Some(key_id), None) => {
            tracing::info!("organisation secrets are wrapped with KMS key {key_id}");
            Ok(Some(KeyConfig::Kms {
                key_id: key_id.to_string(),
            }))
        }
        (None, Some(key)) => {
            let key = zeroize::Zeroizing::new(
                BASE64_STANDARD
                    .decode(key)
                    .context("FOREST_SECRETS_MASTER_KEY was not base64")?,
            );
            anyhow::ensure!(
                key.len() == 32,
                "FOREST_SECRETS_MASTER_KEY must decode to exactly 32 bytes, got {}",
                key.len()
            );
            tracing::info!("organisation secrets are wrapped with a local master key");
            Ok(Some(KeyConfig::Local { master_key: key }))
        }
        (None, None) => {
            tracing::warn!(
                "neither FOREST_SECRETS_KMS_KEY_ID nor FOREST_SECRETS_MASTER_KEY is set; \
                 the organisation secret store is off"
            );
            Ok(None)
        }
    }
}

fn decode_assertion_signing_key(key: Option<&str>) -> anyhow::Result<Option<Vec<u8>>> {
    match key {
        Some(key) if !key.is_empty() => {
            let key = BASE64_STANDARD
                .decode(key)
                .context("FOREST_ASSERTION_SIGNING_KEY was not base64")?;
            anyhow::ensure!(
                key.len() >= 32,
                "FOREST_ASSERTION_SIGNING_KEY must decode to at least 32 bytes, got {}",
                key.len()
            );
            Ok(Some(key))
        }
        _ => {
            tracing::warn!(
                "FOREST_ASSERTION_SIGNING_KEY is not set; assertions are signed with a key \
                 derived from ACCESS_TOKEN_SECRET_KEY, so rotating that secret also rotates \
                 the assertion key. Set a dedicated key."
            );
            Ok(None)
        }
    }
}

fn audience_prefixes(prefixes: Vec<String>) -> anyhow::Result<Vec<String>> {
    let prefixes: Vec<String> = prefixes.into_iter().filter(|p| !p.is_empty()).collect();
    if let Some(bad) = prefixes
        .iter()
        .find(|p| !crate::assertions::is_valid_audience_prefix(p))
    {
        anyhow::bail!(
            "FOREST_ASSERTION_AUDIENCE_PREFIXES entry {bad:?} must end in '.', ':' or '/', \
             or it would also match unrelated audiences"
        );
    }
    Ok(prefixes)
}

#[cfg(test)]
#[path = "cli_secret_keys_tests.rs"]
mod secret_keys_tests;
