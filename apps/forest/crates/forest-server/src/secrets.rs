pub mod crypto;
pub mod keys;
pub mod projection;
pub mod rotator;

use std::sync::Arc;

use anyhow::Context;
use chrono::{DateTime, Utc};
use mire::{AggregateRoot, Command, EventStore, EventStoreError};
use serde_json::json;
use sqlx::PgPool;
use zeroize::Zeroizing;

pub use crate::domains::org_secret::SecretSettings;
use crate::domains::org_secret::{
    self, OrgSecret, OrgSecretCommand, OrgSecretError, OrgSecretEvent, OrgSecretStatus,
};
use forest_infrastructure::ports::terraform::reader;
use forest_models::secret_policy::{SecretUse, Selector, SelectorKind};
pub use keys::KeyConfig;
use keys::{KeyWrapper, WrappedKey};

pub const MAX_VALUE_BYTES: usize = 64 * 1024;
const MAX_PURPOSE_CHARS: usize = 256;

#[derive(Debug, thiserror::Error)]
pub enum SecretError {
    #[error("the secret store is not configured on this server")]
    NotConfigured,
    #[error("{0}")]
    Invalid(String),
    #[error("secret '{0}' not found")]
    NotFound(String),
    #[error("the secret changed while this request ran; retry it")]
    Conflict,
    #[error(
        "secret '{name}' may not be used by {used_by}: its use policy allows only {}",
        .policy.join(", ")
    )]
    Denied {
        name: String,
        used_by: String,
        policy: Vec<String>,
    },
    #[error(
        "version {version} of secret '{name}' is disabled and is its latest version; set a new \
         value to use the secret again"
    )]
    Disabled { name: String, version: i64 },
    #[error(transparent)]
    Internal(#[from] anyhow::Error),
}

impl From<EventStoreError> for SecretError {
    fn from(e: EventStoreError) -> Self {
        match e {
            EventStoreError::ConcurrencyConflict { .. } => SecretError::Conflict,
            e => SecretError::Internal(anyhow::Error::new(e)),
        }
    }
}

pub struct SecretMetadata {
    pub organisation: String,
    pub name: String,
    pub version: i64,
    pub created_at: DateTime<Utc>,
    /// When the value was last set; settings changes do not move it.
    pub updated_at: DateTime<Utc>,
    pub updated_by: String,
    pub description: String,
    pub rotate_after_days: Option<u32>,
    pub policy: Vec<String>,
    pub latest_disabled: bool,
}

impl SecretMetadata {
    pub fn rotation_due(&self, now: DateTime<Utc>) -> bool {
        self.rotate_after_days
            .is_some_and(|days| now - self.updated_at > chrono::Duration::days(days.into()))
    }
}

pub struct SecretVersion {
    pub version: i64,
    pub set_at: DateTime<Utc>,
    pub set_by: String,
    pub disabled_at: Option<DateTime<Utc>>,
    pub disabled_by: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SecretUsage {
    pub kind: &'static str,
    pub name: String,
    pub key: String,
}

pub struct ResolvedSecret {
    pub value: Zeroizing<String>,
    pub version: i64,
}

#[derive(Clone, Copy)]
struct ReaderPin<'a> {
    organisation: &'a str,
    destination: &'a str,
    name: &'a str,
    version: i64,
}

impl<'a> From<&'a reader::Grant> for ReaderPin<'a> {
    fn from(grant: &'a reader::Grant) -> Self {
        Self {
            organisation: grant.organisation(),
            destination: grant.destination(),
            name: grant.name(),
            version: grant.version(),
        }
    }
}

#[derive(Clone, Copy)]
pub(crate) enum TerraformGrant {
    Aws,
    Provider(&'static str),
    PrivateInputs,
}

enum Resolution<'a> {
    Generic {
        name: &'a str,
        used_by: &'a SecretUse,
    },
    Terraform {
        name: &'a str,
        destination: &'a str,
        github_phase: Option<(crate::secret_refs::TerraformPhase, TerraformGrant)>,
    },
    Reader(ReaderPin<'a>),
}

impl Resolution<'_> {
    fn allows(&self, policy: &[String], usage: &str) -> bool {
        match self {
            Self::Generic { name, used_by } => {
                !reader::reserved(name)
                    && policy
                        .iter()
                        .map(|s| Selector::parse(s))
                        .collect::<Result<Vec<_>, _>>()
                        .is_ok_and(|selectors| used_by.allowed_by(&selectors))
            }
            Self::Terraform {
                name,
                destination,
                github_phase,
            } => {
                if destination.contains('*') || policy != [usage] {
                    return false;
                }
                // Migration does not unreserve native grants for ordinary secret
                // resolution, a different destination, or a different purpose.
                !reader::reserved(name)
                    || github_phase.is_some_and(|(phase, grant)| {
                        use crate::secret_refs::TerraformPhase;
                        let suffix = match (phase, grant) {
                            (
                                TerraformPhase::Preview,
                                TerraformGrant::PrivateInputs | TerraformGrant::Provider(_),
                            ) => "preview",
                            (TerraformPhase::Preview | TerraformPhase::Plan, _) => "plan",
                            (TerraformPhase::Apply, _) => "apply",
                        };
                        match grant {
                            TerraformGrant::Aws => {
                                *name == format!("forest-iac-{destination}-{suffix}")
                            }
                            TerraformGrant::PrivateInputs => {
                                *name == format!("forest-{destination}-inputs-{suffix}")
                            }
                            TerraformGrant::Provider(env) => {
                                let prefix = match env {
                                    "CLOUDFLARE_API_TOKEN" => "cloudflare",
                                    "VERCEL_API_TOKEN" => "vercel",
                                    "ALGOLIA_API_KEY" => "algolia",
                                    _ => return false,
                                };
                                *name == format!("forest-{prefix}-{destination}-{suffix}")
                            }
                        }
                    })
            }
            Self::Reader(_) => unreachable!("reader pins have their own version check"),
        }
    }
}

impl ReaderPin<'_> {
    fn check_organisation(self, organisation: &str) -> Result<(), SecretError> {
        if self.organisation != organisation {
            return Err(SecretError::NotFound(self.name.to_owned()));
        }
        Ok(())
    }

    fn check_version(self, version: i64) -> Result<(), SecretError> {
        if version != self.version {
            return Err(SecretError::Invalid(format!(
                "secret '{}' is not at approved version {}",
                self.name, self.version
            )));
        }
        Ok(())
    }

    async fn check(
        self,
        conn: &mut sqlx::PgConnection,
        organisation: &str,
    ) -> Result<(), SecretError> {
        self.check_organisation(organisation)?;
        // Require the current sealed value AND its version record. A missing
        // disable record must not be interpreted as an enabled version.
        let (version, policy, disabled): (i64, Vec<String>, bool) = sqlx::query_as(
            "SELECT s.version, s.policy, v.disabled_at IS NOT NULL
             FROM org_secrets s
             JOIN org_secret_versions v USING (organisation, name, version)
             JOIN org_secret_values val USING (organisation, name, version)
             WHERE s.organisation = $1 AND s.name = $2 AND s.status = 'active'
             FOR SHARE OF s, v, val",
        )
        .bind(organisation)
        .bind(self.name)
        .fetch_optional(conn)
        .await
        .context("check native preview secret")?
        .ok_or_else(|| SecretError::NotFound(self.name.to_owned()))?;

        if disabled {
            return Err(SecretError::Disabled {
                name: self.name.to_owned(),
                version,
            });
        }
        self.check_version(version)?;
        if reader::reserved(self.name)
            && let [only] = policy.as_slice()
            && let Ok(selector) = Selector::parse(only)
            && selector.kind == SelectorKind::Destination
            && selector.pattern == self.destination
            && !selector.pattern.contains('*')
        {
            return Ok(());
        }
        Err(SecretError::Denied {
            name: self.name.to_owned(),
            used_by: format!("destination:{}", self.destination),
            policy,
        })
    }
}

/// Fence both spawn and publication in their caller's transaction. A revoke
/// cannot retract credentials from an already running process, but a revoked
/// grant at publication invalidates its result. Never hold these locks across
/// KMS or the plan itself.
pub(crate) async fn check_reader_grants(
    conn: &mut sqlx::PgConnection,
    organisation: &str,
    grants: &[reader::Grant],
) -> anyhow::Result<()> {
    anyhow::ensure!(!grants.is_empty(), "missing native preview grants");
    for grant in grants {
        ReaderPin::from(grant).check(conn, organisation).await?;
    }
    Ok(())
}

struct Sealed {
    wrapped: WrappedKey,
    nonce: Vec<u8>,
    ciphertext: Vec<u8>,
}

#[derive(Clone)]
pub struct SecretStore {
    db: PgPool,
    events: EventStore,
    keys: Option<Arc<KeyWrapper>>,
}

pub fn validate_name(name: &str) -> Result<(), SecretError> {
    if forest_models::secret_reference::is_valid_secret_name(name) {
        Ok(())
    } else {
        Err(SecretError::Invalid(
            "a secret name is 1-128 characters of A-Z, a-z, 0-9, '-', '_' and '.'".into(),
        ))
    }
}

impl SecretStore {
    pub fn new(db: PgPool, events: EventStore, keys: Option<KeyConfig>) -> Self {
        Self {
            db,
            events,
            keys: keys.map(|k| Arc::new(KeyWrapper::new(k))),
        }
    }

    pub fn is_configured(&self) -> bool {
        self.keys.is_some()
    }

    fn keys(&self) -> Result<&KeyWrapper, SecretError> {
        self.keys.as_deref().ok_or(SecretError::NotConfigured)
    }

    async fn seal(
        &self,
        organisation: &str,
        name: &str,
        version: i64,
        value: &[u8],
    ) -> Result<Sealed, SecretError> {
        let data_key = crypto::new_data_key();
        let (nonce, ciphertext) = crypto::seal(
            &data_key,
            value,
            &crypto::value_aad(organisation, name, version),
        )?;
        let wrapped = self.keys()?.wrap(&data_key, organisation, name).await?;
        Ok(Sealed {
            wrapped,
            nonce,
            ciphertext,
        })
    }

    async fn load(
        &self,
        organisation: &str,
        name: &str,
    ) -> Result<AggregateRoot<OrgSecret>, SecretError> {
        Ok(self
            .events
            .load_or_default::<OrgSecret>(&org_secret::stream_id(organisation, name))
            .await?)
    }

    /// Saves the decided events and applies their projections, the sealed
    /// value and the audit rows in one transaction. KMS calls happen before
    /// this, so no stream lock is held across network I/O; a concurrent
    /// writer surfaces as `SecretError::Conflict`.
    async fn commit(
        &self,
        mut root: AggregateRoot<OrgSecret>,
        events: Vec<OrgSecretEvent>,
        sealed: Option<(&Sealed, DateTime<Utc>)>,
        organisation: &str,
        name: &str,
    ) -> Result<(), SecretError> {
        let base = root.version;
        root.record_many(events.clone());

        let mut scope = self.events.begin_transaction().await?;
        scope.save(&mut root).await?;
        let tx = scope.tx();
        for (offset, event) in events.iter().enumerate() {
            projection::apply_org_secret(
                organisation,
                name,
                base + 1 + offset as i64,
                event,
                &mut **tx,
            )
            .await?;
            write_value(organisation, name, event, sealed, &mut **tx).await?;
            audit(&mut **tx, organisation, name, event).await?;
        }
        scope.commit().await?;
        Ok(())
    }

    pub async fn set(
        &self,
        organisation: &str,
        name: &str,
        value: &str,
        set_by: &str,
    ) -> Result<SecretMetadata, SecretError> {
        self.set_with(organisation, name, value, SecretSettings::default(), set_by)
            .await
    }

    /// Sets the value and applies `settings` in one commit, so a new secret
    /// is never usable before its policy is in place.
    pub async fn set_with(
        &self,
        organisation: &str,
        name: &str,
        value: &str,
        settings: SecretSettings,
        set_by: &str,
    ) -> Result<SecretMetadata, SecretError> {
        validate_name(name)?;
        if value.is_empty() || value.len() > MAX_VALUE_BYTES {
            return Err(SecretError::Invalid(format!(
                "a secret value is 1 to {MAX_VALUE_BYTES} bytes"
            )));
        }
        self.keys()?;
        ensure_organisation(&self.db, organisation).await?;

        let root = self.load(organisation, name).await?;
        let at = Utc::now();
        let mut events = OrgSecretCommand::Set {
            organisation: organisation.to_string(),
            name: name.to_string(),
            set_by: set_by.to_string(),
            at,
        }
        .handle(&root.state)
        .map_err(|e| domain_error(e, name))?;
        let version = root.state.version + 1;
        if !settings.is_empty() {
            let mut after_set = root.state.clone();
            for event in &events {
                mire::Aggregate::apply(&mut after_set, event);
            }
            events.extend(
                OrgSecretCommand::Configure {
                    settings,
                    by: set_by.to_string(),
                    at,
                }
                .handle(&after_set)
                .map_err(|e| domain_error(e, name))?,
            );
        }

        let sealed = self
            .seal(organisation, name, version, value.as_bytes())
            .await?;
        self.commit(root, events, Some((&sealed, at)), organisation, name)
            .await?;

        projection::get(&self.db, organisation, name)
            .await?
            .ok_or_else(|| SecretError::Internal(anyhow::anyhow!("projected secret missing")))
    }

    pub async fn get(
        &self,
        organisation: &str,
        name: &str,
    ) -> Result<Option<SecretMetadata>, SecretError> {
        Ok(projection::get(&self.db, organisation, name).await?)
    }

    pub async fn list(&self, organisation: &str) -> Result<Vec<SecretMetadata>, SecretError> {
        Ok(projection::list(&self.db, organisation).await?)
    }

    pub async fn used_by(
        &self,
        organisation: &str,
    ) -> Result<std::collections::HashMap<String, Vec<SecretUsage>>, SecretError> {
        Ok(projection::used_by(&self.db, organisation).await?)
    }

    pub async fn versions(
        &self,
        organisation: &str,
        name: &str,
    ) -> Result<Vec<SecretVersion>, SecretError> {
        validate_name(name)?;
        if projection::get(&self.db, organisation, name)
            .await?
            .is_none()
        {
            return Err(SecretError::NotFound(name.to_string()));
        }
        Ok(projection::versions(&self.db, organisation, name).await?)
    }

    pub async fn configure(
        &self,
        organisation: &str,
        name: &str,
        settings: SecretSettings,
        by: &str,
    ) -> Result<SecretMetadata, SecretError> {
        validate_name(name)?;
        let root = self.load(organisation, name).await?;
        let events = OrgSecretCommand::Configure {
            settings,
            by: by.to_string(),
            at: Utc::now(),
        }
        .handle(&root.state)
        .map_err(|e| domain_error(e, name))?;
        if !events.is_empty() {
            self.commit(root, events, None, organisation, name).await?;
        }
        projection::get(&self.db, organisation, name)
            .await?
            .ok_or_else(|| SecretError::NotFound(name.to_string()))
    }

    /// The emergency revoke. A disabled version never resolves again; when it
    /// is the latest, the secret fails closed until a new value is set.
    pub async fn disable_version(
        &self,
        organisation: &str,
        name: &str,
        version: i64,
        by: &str,
    ) -> Result<(), SecretError> {
        validate_name(name)?;
        let root = self.load(organisation, name).await?;
        let events = OrgSecretCommand::DisableVersion {
            version,
            by: by.to_string(),
            at: Utc::now(),
        }
        .handle(&root.state)
        .map_err(|e| domain_error(e, name))?;
        if !events.is_empty() {
            self.commit(root, events, None, organisation, name).await?;
        }
        Ok(())
    }

    pub async fn delete(
        &self,
        organisation: &str,
        name: &str,
        deleted_by: &str,
    ) -> Result<(), SecretError> {
        validate_name(name)?;
        let root = self.load(organisation, name).await?;
        let events = OrgSecretCommand::Delete {
            deleted_by: deleted_by.to_string(),
            at: Utc::now(),
        }
        .handle(&root.state)
        .map_err(|e| domain_error(e, name))?;
        self.commit(root, events, None, organisation, name).await
    }

    /// Re-seals one secret under a fresh data key wrapped by the current key
    /// provider. The value and version do not change. Returns false when the
    /// secret does not exist (any more).
    pub async fn reseal(&self, organisation: &str, name: &str) -> Result<bool, SecretError> {
        let keys = self.keys()?;
        let root = self.load(organisation, name).await?;
        if root.state.status != OrgSecretStatus::Active {
            return Ok(false);
        }
        let Some(stored) = read_value(&self.db, organisation, name).await? else {
            return Ok(false);
        };
        if stored.version != root.state.version {
            return Err(SecretError::Conflict);
        }

        let old_key = keys
            .unwrap(
                &stored.key_provider,
                &stored.key_ref,
                &stored.wrapped_key,
                organisation,
                name,
            )
            .await?;
        let aad = crypto::value_aad(organisation, name, stored.version);
        let value = crypto::open(&old_key, &stored.nonce, &stored.ciphertext, &aad)?;
        drop(old_key);
        let sealed = self
            .seal(organisation, name, stored.version, &value)
            .await?;
        drop(value);

        let at = Utc::now();
        let events = OrgSecretCommand::Reseal {
            key_provider: sealed.wrapped.provider.to_string(),
            key_ref: sealed.wrapped.key_ref.clone(),
            at,
        }
        .handle(&root.state)
        .map_err(|e| domain_error(e, name))?;
        self.commit(root, events, Some((&sealed, at)), organisation, name)
            .await?;
        Ok(true)
    }

    /// Re-seals every secret whose data key was drawn before `cutoff`, oldest
    /// first, in batches. A secret that fails is logged and not retried for a
    /// day, so rows that keep failing cannot hold back the rest. Returns how
    /// many were re-sealed.
    pub async fn reseal_sealed_before(&self, cutoff: DateTime<Utc>) -> Result<usize, SecretError> {
        const BATCH: i64 = 100;
        self.keys()?;
        let mut resealed = 0;
        loop {
            let due = sqlx::query!(
                r#"SELECT organisation, name FROM org_secret_values
                   WHERE sealed_at < $1
                     AND (reseal_retry_at IS NULL OR reseal_retry_at <= clock_timestamp())
                   ORDER BY sealed_at LIMIT $2"#,
                cutoff,
                BATCH,
            )
            .fetch_all(&self.db)
            .await
            .context("find secrets due for re-sealing")?;
            let batch = due.len();

            for row in due {
                match self.reseal(&row.organisation, &row.name).await {
                    Ok(true) => resealed += 1,
                    Ok(false) => {}
                    Err(e) => {
                        tracing::error!(
                            organisation = %row.organisation,
                            secret = %row.name,
                            "could not re-seal secret, retrying in a day: {e}"
                        );
                        sqlx::query!(
                            r#"UPDATE org_secret_values
                               SET reseal_retry_at = clock_timestamp() + interval '1 day'
                               WHERE organisation = $1 AND name = $2"#,
                            row.organisation,
                            row.name,
                        )
                        .execute(&self.db)
                        .await
                        .context("defer failed re-seal")?;
                    }
                }
            }

            if batch < BATCH as usize {
                return Ok(resealed);
            }
        }
    }

    /// The plaintext value. Every call, allowed or refused, is recorded as an
    /// org event with its purpose; callers must already have authorised the
    /// caller. `used_by` is checked against the secret's use policy, and the
    /// latest version must not be disabled: there is no fallback to an older
    /// one.
    pub async fn resolve(
        &self,
        organisation: &str,
        name: &str,
        purpose: &str,
        used_by: &SecretUse,
    ) -> Result<ResolvedSecret, SecretError> {
        self.resolve_for(organisation, purpose, Resolution::Generic { name, used_by })
            .await
    }

    pub(crate) async fn resolve_for_terraform(
        &self,
        organisation: &str,
        name: &str,
        purpose: &str,
        destination: &str,
        github_phase: Option<(crate::secret_refs::TerraformPhase, TerraformGrant)>,
    ) -> Result<ResolvedSecret, SecretError> {
        self.resolve_for(
            organisation,
            purpose,
            Resolution::Terraform {
                name,
                destination,
                github_phase,
            },
        )
        .await
    }

    pub(crate) async fn resolve_reader(
        &self,
        organisation: &str,
        purpose: &str,
        grant: &reader::Grant,
    ) -> Result<ResolvedSecret, SecretError> {
        self.resolve_for(organisation, purpose, Resolution::Reader(grant.into()))
            .await
    }

    async fn resolve_for(
        &self,
        organisation: &str,
        purpose: &str,
        resolution: Resolution<'_>,
    ) -> Result<ResolvedSecret, SecretError> {
        let (name, used_by) = match resolution {
            Resolution::Generic { name, used_by } => (name, used_by.to_string()),
            Resolution::Terraform {
                name, destination, ..
            } => (name, format!("destination:{destination}")),
            Resolution::Reader(pin) => {
                pin.check_organisation(organisation)?;
                (pin.name, format!("destination:{}", pin.destination))
            }
        };
        validate_name(name)?;
        let keys = self.keys()?;
        let stored = read_value(&self.db, organisation, name)
            .await?
            .ok_or_else(|| SecretError::NotFound(name.to_string()))?;
        let purpose: String = purpose.chars().take(MAX_PURPOSE_CHARS).collect();

        let access = match resolution {
            Resolution::Reader(pin) => {
                // A rotation between the two reads must not authorize old
                // ciphertext under a newer approval.
                match pin.check_version(stored.version) {
                    Err(e) => Err(e),
                    Ok(()) => {
                        let mut conn = self.db.acquire().await.context("acquire")?;
                        pin.check(&mut conn, organisation).await
                    }
                }
            }
            Resolution::Generic { .. } | Resolution::Terraform { .. } => {
                let (policy, disabled) =
                    projection::access(&self.db, organisation, name, stored.version)
                        .await?
                        .ok_or_else(|| SecretError::NotFound(name.to_owned()))?;
                if disabled {
                    Err(SecretError::Disabled {
                        name: name.to_owned(),
                        version: stored.version,
                    })
                } else if !resolution.allows(&policy, &used_by) {
                    Err(SecretError::Denied {
                        name: name.to_owned(),
                        used_by: used_by.clone(),
                        policy,
                    })
                } else {
                    Ok(())
                }
            }
        };
        if let Err(refusal) = access {
            if matches!(refusal, SecretError::Internal(_)) {
                return Err(refusal);
            }
            let mut conn = self.db.acquire().await.context("acquire")?;
            insert_audit(
                &mut conn,
                organisation,
                name,
                "denied",
                json!({
                    "name": name,
                    "version": stored.version.to_string(),
                    "purpose": purpose,
                    "used_by": used_by,
                    "reason": refusal.to_string(),
                }),
            )
            .await?;
            return Err(refusal);
        }

        let data_key = keys
            .unwrap(
                &stored.key_provider,
                &stored.key_ref,
                &stored.wrapped_key,
                organisation,
                name,
            )
            .await?;
        let plaintext = crypto::open(
            &data_key,
            &stored.nonce,
            &stored.ciphertext,
            &crypto::value_aad(organisation, name, stored.version),
        )?;
        let value = Zeroizing::new(
            String::from_utf8(plaintext.to_vec()).context("secret value is not UTF-8")?,
        );

        let mut conn = self.db.acquire().await.context("acquire")?;
        insert_audit(
            &mut conn,
            organisation,
            name,
            "resolved",
            json!({
                "name": name,
                "version": stored.version.to_string(),
                "purpose": purpose,
                "used_by": used_by,
            }),
        )
        .await?;

        Ok(ResolvedSecret {
            value,
            version: stored.version,
        })
    }
}

fn hubspot_preview_reader() -> ReaderPin<'static> {
    ReaderPin {
        organisation: "understory",
        destination: "hubspot",
        name: reader::hubspot::READER_SECRET,
        version: reader::hubspot::READER_VERSION,
    }
}

impl SecretStore {
    /// Resolve the one approved read-only HubSpot preview grant at its exact
    /// version and destination policy, with the release purpose in the audit.
    pub(crate) async fn resolve_hubspot_preview_reader(
        &self,
        purpose: &str,
    ) -> Result<ResolvedSecret, SecretError> {
        self.resolve_for(
            "understory",
            purpose,
            Resolution::Reader(hubspot_preview_reader()),
        )
        .await
    }

    pub(crate) async fn check_hubspot_preview_reader(&self) -> Result<(), SecretError> {
        let mut conn = self
            .db
            .acquire()
            .await
            .map_err(|e| SecretError::Internal(e.into()))?;
        hubspot_preview_reader()
            .check(&mut conn, "understory")
            .await
    }
}

#[async_trait::async_trait]
impl forest_features::sagas::hubspot_preview_job::Reader for SecretStore {
    async fn read(
        &self,
        job_id: uuid::Uuid,
    ) -> Result<zeroize::Zeroizing<String>, forest_features::sagas::hubspot_preview_job::Error>
    {
        use forest_features::sagas::hubspot_preview_job::Error;
        self.resolve_for(
            "understory",
            &format!("hubspot-pr-preview:{job_id}"),
            Resolution::Reader(hubspot_preview_reader()),
        )
        .await
        .map(|secret| secret.value)
        .map_err(|_| Error::ReaderUnavailable)
    }

    async fn check(&self) -> Result<(), forest_features::sagas::hubspot_preview_job::Error> {
        use forest_features::sagas::hubspot_preview_job::Error;
        let mut conn = self
            .db
            .acquire()
            .await
            .map_err(|_| Error::ReaderUnavailable)?;
        hubspot_preview_reader()
            .check(&mut conn, "understory")
            .await
            .map_err(|_| Error::ReaderUnavailable)
    }
}

fn domain_error(e: OrgSecretError, name: &str) -> SecretError {
    match e {
        OrgSecretError::NotFound => SecretError::NotFound(name.to_string()),
        OrgSecretError::NoSuchVersion(v) => {
            SecretError::NotFound(format!("version {v} of secret '{name}'"))
        }
        OrgSecretError::Invalid(m) => SecretError::Invalid(m),
        OrgSecretError::PolicyChanged => SecretError::Conflict,
    }
}

async fn ensure_organisation(db: &PgPool, organisation: &str) -> Result<(), SecretError> {
    let exists = sqlx::query_scalar!(
        r#"SELECT EXISTS (SELECT 1 FROM organisations WHERE name = $1) AS "exists!""#,
        organisation
    )
    .fetch_one(db)
    .await
    .context("check organisation")?;
    if exists {
        Ok(())
    } else {
        Err(SecretError::NotFound(format!(
            "organisation {organisation}"
        )))
    }
}

struct StoredValue {
    version: i64,
    key_provider: String,
    key_ref: String,
    wrapped_key: Vec<u8>,
    nonce: Vec<u8>,
    ciphertext: Vec<u8>,
}

async fn read_value(
    db: &PgPool,
    organisation: &str,
    name: &str,
) -> anyhow::Result<Option<StoredValue>> {
    let row = sqlx::query!(
        r#"SELECT version, key_provider, key_ref, wrapped_key, nonce, ciphertext
           FROM org_secret_values WHERE organisation = $1 AND name = $2"#,
        organisation,
        name,
    )
    .fetch_optional(db)
    .await
    .context("read sealed secret")?;
    Ok(row.map(|r| StoredValue {
        version: r.version,
        key_provider: r.key_provider,
        key_ref: r.key_ref,
        wrapped_key: r.wrapped_key,
        nonce: r.nonce,
        ciphertext: r.ciphertext,
    }))
}

async fn write_value(
    organisation: &str,
    name: &str,
    event: &OrgSecretEvent,
    sealed: Option<(&Sealed, DateTime<Utc>)>,
    conn: &mut sqlx::PgConnection,
) -> anyhow::Result<()> {
    match (event, sealed) {
        (
            OrgSecretEvent::Set { version, .. } | OrgSecretEvent::Resealed { version, .. },
            Some((sealed, at)),
        ) => {
            sqlx::query!(
                r#"INSERT INTO org_secret_values
                       (organisation, name, version, key_provider, key_ref, wrapped_key, nonce, ciphertext, sealed_at)
                   VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9)
                   ON CONFLICT (organisation, name) DO UPDATE SET
                       version = EXCLUDED.version, key_provider = EXCLUDED.key_provider,
                       key_ref = EXCLUDED.key_ref, wrapped_key = EXCLUDED.wrapped_key,
                       nonce = EXCLUDED.nonce, ciphertext = EXCLUDED.ciphertext,
                       sealed_at = EXCLUDED.sealed_at, reseal_retry_at = NULL"#,
                organisation,
                name,
                version,
                sealed.wrapped.provider,
                sealed.wrapped.key_ref,
                sealed.wrapped.wrapped,
                sealed.nonce,
                sealed.ciphertext,
                at,
            )
            .execute(conn)
            .await
            .context("store sealed secret")?;
        }
        (
            OrgSecretEvent::MetadataUpdated { .. }
            | OrgSecretEvent::PolicySet { .. }
            | OrgSecretEvent::VersionDisabled { .. },
            _,
        ) => {}
        (OrgSecretEvent::Deleted { .. }, _) => {
            sqlx::query!(
                "DELETE FROM org_secret_values WHERE organisation = $1 AND name = $2",
                organisation,
                name,
            )
            .execute(conn)
            .await
            .context("destroy sealed secret")?;
        }
        (_, None) => anyhow::bail!("a set or re-seal needs its sealed value"),
    }
    Ok(())
}

async fn audit(
    conn: &mut sqlx::PgConnection,
    organisation: &str,
    name: &str,
    event: &OrgSecretEvent,
) -> anyhow::Result<()> {
    let (action, metadata) = match event {
        OrgSecretEvent::Set {
            version, set_by, ..
        } => (
            "set",
            json!({ "name": name, "version": version.to_string(), "by": set_by }),
        ),
        OrgSecretEvent::Resealed {
            version,
            key_provider,
            key_ref,
            ..
        } => (
            "resealed",
            json!({ "name": name, "version": version.to_string(), "key_provider": key_provider, "key_ref": key_ref }),
        ),
        OrgSecretEvent::Deleted {
            version,
            deleted_by,
            ..
        } => (
            "deleted",
            json!({ "name": name, "version": version.to_string(), "by": deleted_by }),
        ),
        OrgSecretEvent::MetadataUpdated {
            description,
            rotate_after_days,
            updated_by,
            ..
        } => (
            "metadata_updated",
            json!({
                "name": name,
                "description": description,
                "rotate_after_days": rotate_after_days.map(|d| d.to_string()).unwrap_or_default(),
                "by": updated_by,
            }),
        ),
        OrgSecretEvent::PolicySet {
            selectors, set_by, ..
        } => (
            "policy_set",
            json!({ "name": name, "policy": selectors.join(","), "by": set_by }),
        ),
        OrgSecretEvent::VersionDisabled {
            version,
            disabled_by,
            ..
        } => (
            "version_disabled",
            json!({ "name": name, "version": version.to_string(), "by": disabled_by }),
        ),
    };
    insert_audit(conn, organisation, name, action, metadata).await
}

async fn insert_audit(
    conn: &mut sqlx::PgConnection,
    organisation: &str,
    name: &str,
    action: &str,
    metadata: serde_json::Value,
) -> anyhow::Result<()> {
    sqlx::query!(
        r#"INSERT INTO org_events (organisation, project, resource_type, action, resource_id, metadata)
           VALUES ($1, '', 'secret', $2, $3, $4)"#,
        organisation,
        action,
        name,
        metadata,
    )
    .execute(conn)
    .await
    .context("audit secret")?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    const PIN: ReaderPin<'static> = ReaderPin {
        organisation: "example",
        destination: "data-dev",
        name: "forest-iac-data-dev-plan",
        version: 1,
    };

    fn settings(selectors: &[&str]) -> SecretSettings {
        SecretSettings {
            policy: Some(selectors.iter().map(|s| s.to_string()).collect()),
            ..Default::default()
        }
    }

    async fn store(db: PgPool) -> SecretStore {
        let events = EventStore::new(db.clone());
        events.migrate().await.unwrap();
        sqlx::query(
            "INSERT INTO organisations (id, name)
             VALUES (gen_random_uuid(), 'example'), (gen_random_uuid(), 'other')",
        )
        .execute(&db)
        .await
        .unwrap();
        let store = SecretStore::new(
            db,
            events,
            Some(KeyConfig::Local {
                master_key: Zeroizing::new(vec![1; 32]),
            }),
        );
        for org in ["example", "other"] {
            store
                .set_with(
                    org,
                    PIN.name,
                    org,
                    settings(&["destination:data-dev"]),
                    "test",
                )
                .await
                .unwrap();
        }
        store
    }

    async fn resolve(
        store: &SecretStore,
        org: &str,
        pin: ReaderPin<'_>,
    ) -> Result<ResolvedSecret, SecretError> {
        store
            .resolve_for(org, "native-preview:test", Resolution::Reader(pin))
            .await
    }

    #[sqlx::test(migrations = "./migrations")]
    async fn a_reader_requires_its_own_tenant_and_a_single_literal_destination(db: PgPool) {
        let store = store(db).await;
        assert!(matches!(
            resolve(&store, "other", PIN).await,
            Err(SecretError::NotFound(_))
        ));
        assert!(matches!(
            resolve(
                &store,
                "example",
                ReaderPin {
                    destination: "data-prod",
                    ..PIN
                }
            )
            .await,
            Err(SecretError::Denied { .. })
        ));
        let allowed = resolve(&store, "example", PIN).await.unwrap();
        assert_eq!(allowed.value.as_str(), "example");
        for policy in [
            &[][..],
            &["destination:data-*"],
            &["destination:data-dev", "project:billing"],
            &["destination:data-prod"],
        ] {
            store
                .configure("example", PIN.name, settings(policy), "test")
                .await
                .unwrap();
            assert!(
                matches!(
                    resolve(&store, "example", PIN).await,
                    Err(SecretError::Denied { .. })
                ),
                "{policy:?}"
            );
        }
    }

    #[sqlx::test(migrations = "./migrations")]
    async fn only_the_pr_reader_port_can_resolve_hubspot_reader_v1(db: PgPool) {
        use forest_features::sagas::hubspot_preview_job::{Error, Reader};

        let store = store(db.clone()).await;
        sqlx::query(
            "INSERT INTO organisations (id, name) VALUES (gen_random_uuid(), 'understory')",
        )
        .execute(&db)
        .await
        .unwrap();
        let name = reader::hubspot::READER_SECRET;
        store
            .set_with(
                "understory",
                name,
                "synthetic-reader-v1",
                settings(&["destination:hubspot"]),
                "test",
            )
            .await
            .unwrap();
        let dest = SecretUse {
            destination: Some("hubspot".to_owned()),
            ..SecretUse::default()
        };
        assert!(matches!(
            store.resolve("understory", name, "generic", &dest).await,
            Err(SecretError::Denied { .. })
        ));
        let job = uuid::Uuid::now_v7();
        assert_eq!(
            Reader::read(&store, job).await.unwrap().as_str(),
            "synthetic-reader-v1"
        );
        assert_eq!(Reader::check(&store).await, Ok(()));
        let metadata: serde_json::Value = sqlx::query_scalar(
            "SELECT metadata FROM org_events WHERE organisation = 'understory' AND action = 'resolved'",
        )
        .fetch_one(&db)
        .await
        .unwrap();
        assert_eq!(metadata["purpose"], format!("hubspot-pr-preview:{job}"));
        assert!(!metadata.to_string().contains("synthetic-reader-v1"));
        store
            .configure("understory", name, settings(&["destination:hub*"]), "test")
            .await
            .unwrap();
        assert_eq!(Reader::check(&store).await, Err(Error::ReaderUnavailable));
        store
            .configure(
                "understory",
                name,
                settings(&["destination:hubspot"]),
                "test",
            )
            .await
            .unwrap();
        store
            .set("understory", name, "synthetic-reader-v2", "test")
            .await
            .unwrap();
        assert_eq!(Reader::check(&store).await, Err(Error::ReaderUnavailable));
        assert_eq!(
            Reader::read(&store, job).await.err(),
            Some(Error::ReaderUnavailable)
        );
    }

    #[sqlx::test(migrations = "./migrations")]
    async fn rotation_and_disable_invalidate_a_previously_resolved_reader(db: PgPool) {
        let store = store(db.clone()).await;
        let next = ReaderPin { version: 2, ..PIN };
        assert!(matches!(
            resolve(&store, "example", next).await,
            Err(SecretError::Invalid(_))
        ));
        assert_eq!(resolve(&store, "example", PIN).await.unwrap().version, 1);

        // A writer cannot commit a revoke between the fence and publication.
        let mut tx = db.begin().await.unwrap();
        PIN.check(&mut tx, "example").await.unwrap();
        let locked = sqlx::query(
            "SELECT name FROM org_secrets WHERE organisation = $1 AND name = $2 FOR UPDATE NOWAIT",
        )
        .bind(PIN.organisation)
        .bind(PIN.name)
        .execute(&db)
        .await
        .unwrap_err();
        assert_eq!(
            locked.as_database_error().unwrap().code().as_deref(),
            Some("55P03")
        );
        tx.commit().await.unwrap();

        store.set("example", PIN.name, "new", "test").await.unwrap();
        let mut conn = db.acquire().await.unwrap();
        assert!(matches!(
            PIN.check(&mut conn, "example").await,
            Err(SecretError::Invalid(_))
        ));
        assert!(matches!(
            resolve(&store, "example", PIN).await,
            Err(SecretError::Invalid(_))
        ));
        assert_eq!(
            resolve(&store, "example", next)
                .await
                .unwrap()
                .value
                .as_str(),
            "new"
        );

        store
            .disable_version("example", PIN.name, 2, "test")
            .await
            .unwrap();
        assert!(matches!(
            next.check(&mut conn, "example").await,
            Err(SecretError::Disabled { version: 2, .. })
        ));
        assert!(matches!(
            resolve(&store, "example", next).await,
            Err(SecretError::Disabled { version: 2, .. })
        ));

        sqlx::query("DELETE FROM org_secret_versions WHERE organisation = $1 AND name = $2")
            .bind(PIN.organisation)
            .bind(PIN.name)
            .execute(&mut *conn)
            .await
            .unwrap();
        assert!(matches!(
            resolve(&store, "example", next).await,
            Err(SecretError::NotFound(_))
        ));
    }
}
