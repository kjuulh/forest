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

use crate::domains::org_secret::{
    self, OrgSecret, OrgSecretCommand, OrgSecretError, OrgSecretEvent, OrgSecretStatus,
};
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
    pub updated_at: DateTime<Utc>,
    pub updated_by: String,
}

pub struct ResolvedSecret {
    pub value: Zeroizing<String>,
    pub version: i64,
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
        let events = OrgSecretCommand::Set {
            organisation: organisation.to_string(),
            name: name.to_string(),
            set_by: set_by.to_string(),
            at,
        }
        .handle(&root.state)
        .map_err(|e| domain_error(e, name))?;
        let version = root.state.version + 1;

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

    /// The plaintext value. Every call is recorded as an org event with its
    /// purpose; callers must already have authorised the caller.
    pub async fn resolve(
        &self,
        organisation: &str,
        name: &str,
        purpose: &str,
    ) -> Result<ResolvedSecret, SecretError> {
        validate_name(name)?;
        let keys = self.keys()?;
        let stored = read_value(&self.db, organisation, name)
            .await?
            .ok_or_else(|| SecretError::NotFound(name.to_string()))?;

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

        let purpose: String = purpose.chars().take(MAX_PURPOSE_CHARS).collect();
        let mut conn = self.db.acquire().await.context("acquire")?;
        insert_audit(
            &mut conn,
            organisation,
            name,
            "resolved",
            json!({ "name": name, "version": stored.version.to_string(), "purpose": purpose }),
        )
        .await?;

        Ok(ResolvedSecret {
            value,
            version: stored.version,
        })
    }
}

fn domain_error(e: OrgSecretError, name: &str) -> SecretError {
    match e {
        OrgSecretError::NotFound => SecretError::NotFound(name.to_string()),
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
