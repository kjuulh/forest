#[derive(clap::Parser)]
#[command(author, version, about, long_about = None)]
pub struct Command {
    /// Replace application responses with maintenance-safe defaults.
    #[arg(long, env = "FORAGE_MAINTENANCE_MODE", default_value = "false")]
    pub maintenance_mode: bool,

    /// Local development only: with neither FORAGE_INTEGRATIONS_KMS_KEY_ID nor INTEGRATION_CONFIG_KEY,
    /// seal integration configs with a fixed, public key instead of refusing to start. Never set this
    /// on a deployed Forage.
    #[arg(long, env = "FORAGE_INSECURE_DEV_INTEGRATION_KEY", default_value = "false")]
    pub insecure_dev_integration_key: bool,

    /// Enrol one PR in the validation-only Forest preview bot. JSON scope;
    /// absent disables signed intake and all annotation writes.
    #[arg(long, env = "FORAGE_GITHUB_PR_PREVIEW", value_parser = crate::github_pr_preview::parse_scope)]
    pub(crate) github_pr_preview: Option<crate::github_pr_preview::Scope>,
}

/// Public on purpose: it only stands in where nothing real is stored.
const DEV_INTEGRATION_KEY: &str = "forage-local-development-integration-key-not-secret";

pub struct IntegrationKeyEnv {
    pub kms_key_id: Option<String>,
    pub config_key: Option<String>,
    pub legacy_key: Option<String>,
    pub insecure_dev: bool,
}

impl IntegrationKeyEnv {
    pub fn from_env(insecure_dev: bool) -> Self {
        let var = |name: &str| std::env::var(name).ok().filter(|v| !v.is_empty());
        Self {
            kms_key_id: var("FORAGE_INTEGRATIONS_KMS_KEY_ID"),
            config_key: var("INTEGRATION_CONFIG_KEY"),
            legacy_key: var("INTEGRATION_ENCRYPTION_KEY"),
            insecure_dev,
        }
    }
}

/// How integration configs are sealed: KMS when configured, otherwise the
/// independent INTEGRATION_CONFIG_KEY. INTEGRATION_ENCRYPTION_KEY only reads
/// the retired XOR rows; those rows expose it, so nothing is derived from it.
pub fn integration_keys(
    env: IntegrationKeyEnv,
) -> anyhow::Result<(forage_db::IntegrationKeys, &'static str)> {
    use forage_db::{IntegrationKeys, KmsWrapper, LocalKey, Sealer};

    if let (Some(config), Some(legacy)) = (&env.config_key, &env.legacy_key)
        && config == legacy
    {
        anyhow::bail!(
            "INTEGRATION_CONFIG_KEY must not equal INTEGRATION_ENCRYPTION_KEY: the legacy key is \
             exposed by the XOR-encoded rows it protected. Generate a new one with \
             `openssl rand -base64 48`"
        );
    }
    let local = env
        .config_key
        .as_deref()
        .map(|k| LocalKey::from_config(k.as_bytes()))
        .transpose()
        .map_err(|e| anyhow::anyhow!("{e}"))?;
    let legacy = env.legacy_key.map(|k| zeroize::Zeroizing::new(k.into_bytes()));

    let (sealer, local, provider) = match (env.kms_key_id, local) {
        (Some(key_id), local) => (
            Sealer::Kms(std::sync::Arc::new(KmsWrapper::new(key_id))),
            local,
            "kms",
        ),
        (None, Some(local)) => (Sealer::Local(local), None, "local"),
        (None, None) if env.insecure_dev => (
            Sealer::Local(
                LocalKey::from_config(DEV_INTEGRATION_KEY.as_bytes())
                    .map_err(|e| anyhow::anyhow!("{e}"))?,
            ),
            None,
            "insecure-dev",
        ),
        (None, None) => anyhow::bail!(
            "no key for integration credentials: set FORAGE_INTEGRATIONS_KMS_KEY_ID (deployed \
             Forage) or INTEGRATION_CONFIG_KEY (at least 32 random bytes, for example \
             `openssl rand -base64 48`). For local development only, set \
             FORAGE_INSECURE_DEV_INTEGRATION_KEY=true"
        ),
    };
    Ok((IntegrationKeys::new(sealer, local, legacy), provider))
}

#[cfg(test)]
mod tests {
    use super::*;
    use forage_db::config_crypto::StoredFormat;

    fn env(kms: Option<&str>, config: Option<&str>, legacy: Option<&str>, dev: bool) -> IntegrationKeyEnv {
        IntegrationKeyEnv {
            kms_key_id: kms.map(Into::into),
            config_key: config.map(Into::into),
            legacy_key: legacy.map(Into::into),
            insecure_dev: dev,
        }
    }

    const LOCAL: &str = "independent-local-config-key-0123456789";

    #[test]
    fn kms_seals_when_configured() {
        let (keys, provider) =
            integration_keys(env(Some("arn:aws:kms:eu-west-1:1:key/k"), None, None, false)).unwrap();
        assert_eq!(provider, "kms");
        assert_eq!(keys.sealing_format(), StoredFormat::Kms);
    }

    #[test]
    fn the_local_key_seals_without_kms() {
        let (keys, provider) = integration_keys(env(None, Some(LOCAL), None, false)).unwrap();
        assert_eq!(provider, "local");
        assert_eq!(keys.sealing_format(), StoredFormat::Local);
    }

    #[test]
    fn the_legacy_key_alone_is_not_enough_to_start() {
        let err = integration_keys(env(None, None, Some(LOCAL), false)).err().unwrap().to_string();
        assert!(err.contains("no key for integration credentials"), "{err}");
    }

    #[test]
    fn without_any_key_forage_refuses_to_start() {
        assert!(integration_keys(env(None, None, None, false)).is_err());
    }

    #[test]
    fn the_local_key_must_not_reuse_the_legacy_key() {
        let err = integration_keys(env(None, Some(LOCAL), Some(LOCAL), false)).err().unwrap().to_string();
        assert!(err.contains("must not equal"), "{err}");
    }

    #[test]
    fn a_short_local_key_is_refused() {
        assert!(integration_keys(env(None, Some("short"), None, false)).is_err());
    }

    #[test]
    fn the_development_key_needs_an_explicit_opt_in() {
        let (_, provider) = integration_keys(env(None, None, None, true)).unwrap();
        assert_eq!(provider, "insecure-dev");
    }
}
