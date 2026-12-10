use anyhow::Context;
use chrono::{DateTime, Utc};
use mire::{AggregateRoot, Command, EventStore, EventStoreError};
use sqlx::{PgConnection, PgPool};

use crate::domains::policy_script::{
    self, PolicyScript, PolicyScriptCommand, PolicyScriptError, PolicyScriptEvent,
};

#[derive(Debug, thiserror::Error)]
pub enum PolicyScriptStoreError {
    #[error("{0}")]
    Invalid(String),
    #[error("{0} not found")]
    NotFound(String),
    #[error("the policy script changed while this request ran; retry it")]
    Conflict,
    #[error(transparent)]
    Internal(#[from] anyhow::Error),
}

impl From<EventStoreError> for PolicyScriptStoreError {
    fn from(e: EventStoreError) -> Self {
        match e {
            EventStoreError::ConcurrencyConflict { .. } => PolicyScriptStoreError::Conflict,
            e => PolicyScriptStoreError::Internal(anyhow::Error::new(e)),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PolicyScriptRecord {
    pub organisation: String,
    pub name: String,
    pub version: u32,
    pub hash: String,
    pub status: String,
    pub published_at: DateTime<Utc>,
    pub published_by: String,
    pub retired_at: Option<DateTime<Utc>>,
    pub retired_by: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PolicyScriptVersion {
    pub version: u32,
    pub hash: String,
    pub script: String,
    pub published_at: DateTime<Utc>,
    pub published_by: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Published {
    pub version: u32,
    pub hash: String,
    pub published: bool,
}

#[derive(Clone)]
pub struct PolicyScripts {
    db: PgPool,
    events: EventStore,
}

impl PolicyScripts {
    pub fn new(db: PgPool, events: EventStore) -> Self {
        Self { db, events }
    }

    pub async fn publish(
        &self,
        organisation: &str,
        name: &str,
        script: &str,
        by: &str,
    ) -> Result<Published, PolicyScriptStoreError> {
        ensure_organisation(&self.db, organisation).await?;
        let root = self.load(organisation, name).await?;
        let events = PolicyScriptCommand::Publish {
            organisation: organisation.to_string(),
            name: name.to_string(),
            script: script.to_string(),
            by: by.to_string(),
            at: Utc::now(),
        }
        .handle(&root.state)
        .map_err(|e| domain_error(e, name))?;
        let published = !events.is_empty();
        let mut after = root.state.clone();
        for event in &events {
            mire::Aggregate::apply(&mut after, event);
        }
        self.commit(root, events, organisation, name).await?;
        Ok(Published {
            version: after.version,
            hash: after.hash,
            published,
        })
    }

    pub async fn retire(
        &self,
        organisation: &str,
        name: &str,
        by: &str,
    ) -> Result<PolicyScriptRecord, PolicyScriptStoreError> {
        let root = self.load(organisation, name).await?;
        let events = PolicyScriptCommand::Retire {
            by: by.to_string(),
            at: Utc::now(),
        }
        .handle(&root.state)
        .map_err(|e| domain_error(e, name))?;
        self.commit(root, events, organisation, name).await?;
        self.get(organisation, name)
            .await?
            .ok_or_else(|| PolicyScriptStoreError::NotFound(format!("policy script '{name}'")))
    }

    pub async fn list(
        &self,
        organisation: &str,
    ) -> Result<Vec<PolicyScriptRecord>, PolicyScriptStoreError> {
        let rows = sqlx::query!(
            r#"SELECT organisation, name, version, hash, status, published_at, published_by,
                      retired_at, retired_by
               FROM policy_scripts WHERE organisation = $1 ORDER BY name"#,
            organisation
        )
        .fetch_all(&self.db)
        .await
        .context("list policy scripts")?;
        Ok(rows
            .into_iter()
            .map(|r| PolicyScriptRecord {
                organisation: r.organisation,
                name: r.name,
                version: r.version as u32,
                hash: r.hash,
                status: r.status,
                published_at: r.published_at,
                published_by: r.published_by,
                retired_at: r.retired_at,
                retired_by: r.retired_by,
            })
            .collect())
    }

    pub async fn get(
        &self,
        organisation: &str,
        name: &str,
    ) -> Result<Option<PolicyScriptRecord>, PolicyScriptStoreError> {
        let row = sqlx::query!(
            r#"SELECT organisation, name, version, hash, status, published_at, published_by,
                      retired_at, retired_by
               FROM policy_scripts WHERE organisation = $1 AND name = $2"#,
            organisation,
            name
        )
        .fetch_optional(&self.db)
        .await
        .context("get policy script")?;
        Ok(row.map(|r| PolicyScriptRecord {
            organisation: r.organisation,
            name: r.name,
            version: r.version as u32,
            hash: r.hash,
            status: r.status,
            published_at: r.published_at,
            published_by: r.published_by,
            retired_at: r.retired_at,
            retired_by: r.retired_by,
        }))
    }

    pub async fn version(
        &self,
        organisation: &str,
        name: &str,
        version: u32,
    ) -> Result<Option<PolicyScriptVersion>, PolicyScriptStoreError> {
        let row = sqlx::query!(
            r#"SELECT version, hash, script, published_at, published_by
               FROM policy_script_versions
               WHERE organisation = $1 AND name = $2 AND version = $3"#,
            organisation,
            name,
            version as i32
        )
        .fetch_optional(&self.db)
        .await
        .context("get policy script version")?;
        Ok(row.map(|r| PolicyScriptVersion {
            version: r.version as u32,
            hash: r.hash,
            script: r.script,
            published_at: r.published_at,
            published_by: r.published_by,
        }))
    }

    async fn load(
        &self,
        organisation: &str,
        name: &str,
    ) -> Result<AggregateRoot<PolicyScript>, PolicyScriptStoreError> {
        Ok(self
            .events
            .load_or_default::<PolicyScript>(&policy_script::stream_id(organisation, name))
            .await?)
    }

    async fn commit(
        &self,
        mut root: AggregateRoot<PolicyScript>,
        events: Vec<PolicyScriptEvent>,
        organisation: &str,
        name: &str,
    ) -> Result<(), PolicyScriptStoreError> {
        if events.is_empty() {
            return Ok(());
        }
        let base = root.version;
        root.record_many(events.clone());
        let mut scope = self.events.begin_transaction().await?;
        scope.save(&mut root).await?;
        for (offset, event) in events.iter().enumerate() {
            apply_policy_script(
                organisation,
                name,
                base + 1 + offset as i64,
                event,
                scope.tx(),
            )
            .await?;
        }
        scope.commit().await?;
        Ok(())
    }
}

/// The single definition of what a policy-script event means for the
/// `policy_scripts` and `policy_script_versions` read models. Guarded by
/// stream version, so a replayed or older event never moves a row backwards.
pub async fn apply_policy_script(
    organisation: &str,
    name: &str,
    stream_version: i64,
    event: &PolicyScriptEvent,
    conn: &mut PgConnection,
) -> anyhow::Result<()> {
    match event {
        PolicyScriptEvent::Published {
            version,
            hash,
            script,
            published_by,
            at,
            ..
        } => {
            let version = *version as i32;
            sqlx::query!(
                r#"INSERT INTO policy_script_versions
                       (organisation, name, version, hash, script, published_at, published_by,
                        stream_version)
                   VALUES ($1, $2, $3, $4, $5, $6, $7, $8)
                   ON CONFLICT (organisation, name, version) DO NOTHING"#,
                organisation,
                name,
                version,
                hash,
                script,
                at,
                published_by,
                stream_version,
            )
            .execute(&mut *conn)
            .await
            .context("project policy script version")?;
            sqlx::query!(
                r#"INSERT INTO policy_scripts
                       (organisation, name, version, hash, status, published_at, published_by,
                        stream_version)
                   VALUES ($1, $2, $3, $4, 'active', $5, $6, $7)
                   ON CONFLICT (organisation, name) DO UPDATE SET
                       version = EXCLUDED.version, hash = EXCLUDED.hash, status = 'active',
                       published_at = EXCLUDED.published_at,
                       published_by = EXCLUDED.published_by,
                       retired_at = NULL, retired_by = NULL,
                       stream_version = EXCLUDED.stream_version
                   WHERE policy_scripts.stream_version < EXCLUDED.stream_version"#,
                organisation,
                name,
                version,
                hash,
                at,
                published_by,
                stream_version,
            )
            .execute(conn)
            .await
            .context("project policy script")?;
        }
        PolicyScriptEvent::Retired { retired_by, at, .. } => {
            sqlx::query!(
                r#"UPDATE policy_scripts
                   SET status = 'retired', retired_at = $3, retired_by = $4, stream_version = $5
                   WHERE organisation = $1 AND name = $2 AND stream_version < $5"#,
                organisation,
                name,
                at,
                retired_by,
                stream_version,
            )
            .execute(conn)
            .await
            .context("project policy script retirement")?;
        }
    }
    Ok(())
}

fn domain_error(e: PolicyScriptError, name: &str) -> PolicyScriptStoreError {
    match e {
        PolicyScriptError::NotFound => {
            PolicyScriptStoreError::NotFound(format!("policy script '{name}'"))
        }
        PolicyScriptError::Invalid(m) => PolicyScriptStoreError::Invalid(m),
    }
}

async fn ensure_organisation(
    db: &PgPool,
    organisation: &str,
) -> Result<(), PolicyScriptStoreError> {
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
        Err(PolicyScriptStoreError::NotFound(format!(
            "organisation {organisation}"
        )))
    }
}
