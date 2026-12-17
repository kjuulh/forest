use std::collections::HashMap;

use anyhow::Context;
use chrono::{DateTime, Utc};
use forest_models::SecretReference;
use sqlx::{PgConnection, PgPool};

use forest_persistence::repositories::event_sinks::{EventSinks, PgEventSinks};

use super::{SecretMetadata, SecretUsage, SecretVersion};
use crate::domains::org_secret::OrgSecretEvent;

/// The single definition of what an org-secret event means for the
/// `org_secrets` read model. Guarded by stream version, so replaying an event
/// or applying an older one never moves a row backwards.
pub async fn apply_org_secret(
    organisation: &str,
    name: &str,
    stream_version: i64,
    event: &OrgSecretEvent,
    conn: &mut PgConnection,
) -> anyhow::Result<()> {
    match event {
        OrgSecretEvent::Set {
            version,
            set_by,
            at,
            ..
        } => {
            let applied = sqlx::query!(
                r#"INSERT INTO org_secrets
                       (organisation, name, version, status, created_at, updated_at, updated_by, stream_version)
                   VALUES ($1, $2, $3, 'active', $4, $4, $5, $6)
                   ON CONFLICT (organisation, name) DO UPDATE SET
                       version = EXCLUDED.version, status = 'active',
                       created_at = CASE WHEN org_secrets.status = 'deleted'
                                         THEN EXCLUDED.created_at ELSE org_secrets.created_at END,
                       updated_at = EXCLUDED.updated_at, updated_by = EXCLUDED.updated_by,
                       stream_version = EXCLUDED.stream_version
                   WHERE org_secrets.stream_version < EXCLUDED.stream_version"#,
                organisation,
                name,
                version,
                at,
                set_by,
                stream_version,
            )
            .execute(&mut *conn)
            .await
            .context("project secret set")?
            .rows_affected();
            if applied == 0 {
                return Ok(());
            }
            sqlx::query!(
                r#"INSERT INTO org_secret_versions
                       (organisation, name, version, set_at, set_by, stream_version)
                   VALUES ($1, $2, $3, $4, $5, $6)
                   ON CONFLICT (organisation, name, version) DO NOTHING"#,
                organisation,
                name,
                version,
                at,
                set_by,
                stream_version,
            )
            .execute(conn)
            .await
            .context("project secret version")?;
        }
        OrgSecretEvent::Resealed { .. } => {
            sqlx::query!(
                r#"UPDATE org_secrets SET stream_version = $3
                   WHERE organisation = $1 AND name = $2 AND stream_version < $3"#,
                organisation,
                name,
                stream_version,
            )
            .execute(conn)
            .await
            .context("project secret re-seal")?;
        }
        OrgSecretEvent::Deleted { deleted_by, at, .. } => {
            let applied = sqlx::query!(
                r#"UPDATE org_secrets
                   SET status = 'deleted', updated_at = $3, updated_by = $4, stream_version = $5,
                       description = '', rotate_after_days = NULL, policy = '{}'
                   WHERE organisation = $1 AND name = $2 AND stream_version < $5"#,
                organisation,
                name,
                at,
                deleted_by,
                stream_version,
            )
            .execute(&mut *conn)
            .await
            .context("project secret delete")?
            .rows_affected();
            if applied > 0 {
                sqlx::query!(
                    "DELETE FROM org_secret_versions WHERE organisation = $1 AND name = $2",
                    organisation,
                    name,
                )
                .execute(conn)
                .await
                .context("project secret delete versions")?;
            }
        }
        OrgSecretEvent::MetadataUpdated {
            description,
            rotate_after_days,
            ..
        } => {
            sqlx::query!(
                r#"UPDATE org_secrets
                   SET description = $3, rotate_after_days = $4, stream_version = $5
                   WHERE organisation = $1 AND name = $2 AND stream_version < $5"#,
                organisation,
                name,
                description,
                rotate_after_days.map(|d| d as i32),
                stream_version,
            )
            .execute(conn)
            .await
            .context("project secret metadata")?;
        }
        OrgSecretEvent::PolicySet { selectors, .. } => {
            sqlx::query!(
                r#"UPDATE org_secrets SET policy = $3, stream_version = $4
                   WHERE organisation = $1 AND name = $2 AND stream_version < $4"#,
                organisation,
                name,
                selectors,
                stream_version,
            )
            .execute(conn)
            .await
            .context("project secret policy")?;
        }
        OrgSecretEvent::VersionDisabled {
            version,
            disabled_by,
            at,
        } => {
            let applied = sqlx::query!(
                r#"UPDATE org_secrets SET stream_version = $3
                   WHERE organisation = $1 AND name = $2 AND stream_version < $3"#,
                organisation,
                name,
                stream_version,
            )
            .execute(&mut *conn)
            .await
            .context("project secret version disabled")?
            .rows_affected();
            if applied > 0 {
                sqlx::query!(
                    r#"INSERT INTO org_secret_versions
                           (organisation, name, version, set_at, set_by, disabled_at, disabled_by, stream_version)
                       VALUES ($1, $2, $3, $4, '', $4, $5, $6)
                       ON CONFLICT (organisation, name, version) DO UPDATE SET
                           disabled_at = EXCLUDED.disabled_at, disabled_by = EXCLUDED.disabled_by,
                           stream_version = EXCLUDED.stream_version
                       WHERE org_secret_versions.disabled_at IS NULL"#,
                    organisation,
                    name,
                    version,
                    at,
                    disabled_by,
                    stream_version,
                )
                .execute(conn)
                .await
                .context("project disabled version")?;
            }
        }
    }
    Ok(())
}

struct MetadataRow {
    organisation: String,
    name: String,
    version: i64,
    created_at: DateTime<Utc>,
    updated_at: DateTime<Utc>,
    updated_by: String,
    description: String,
    rotate_after_days: Option<i32>,
    policy: Vec<String>,
    latest_disabled: bool,
}

impl From<MetadataRow> for SecretMetadata {
    fn from(r: MetadataRow) -> Self {
        SecretMetadata {
            organisation: r.organisation,
            name: r.name,
            version: r.version,
            created_at: r.created_at,
            updated_at: r.updated_at,
            updated_by: r.updated_by,
            description: r.description,
            rotate_after_days: r.rotate_after_days.and_then(|d| u32::try_from(d).ok()),
            policy: r.policy,
            latest_disabled: r.latest_disabled,
        }
    }
}

pub async fn list(db: &PgPool, organisation: &str) -> anyhow::Result<Vec<SecretMetadata>> {
    let rows = sqlx::query_as!(
        MetadataRow,
        r#"SELECT s.organisation, s.name, s.version, s.created_at, s.updated_at, s.updated_by,
                  s.description, s.rotate_after_days, s.policy,
                  (v.disabled_at IS NOT NULL) AS "latest_disabled!"
           FROM org_secrets s
           LEFT JOIN org_secret_versions v
             ON v.organisation = s.organisation AND v.name = s.name AND v.version = s.version
           WHERE s.organisation = $1 AND s.status = 'active' ORDER BY s.name"#,
        organisation,
    )
    .fetch_all(db)
    .await
    .context("list secrets")?;
    Ok(rows.into_iter().map(Into::into).collect())
}

pub async fn get(
    db: &PgPool,
    organisation: &str,
    name: &str,
) -> anyhow::Result<Option<SecretMetadata>> {
    let row = sqlx::query_as!(
        MetadataRow,
        r#"SELECT s.organisation, s.name, s.version, s.created_at, s.updated_at, s.updated_by,
                  s.description, s.rotate_after_days, s.policy,
                  (v.disabled_at IS NOT NULL) AS "latest_disabled!"
           FROM org_secrets s
           LEFT JOIN org_secret_versions v
             ON v.organisation = s.organisation AND v.name = s.name AND v.version = s.version
           WHERE s.organisation = $1 AND s.name = $2 AND s.status = 'active'"#,
        organisation,
        name,
    )
    .fetch_optional(db)
    .await
    .context("get secret")?;
    Ok(row.map(Into::into))
}

pub async fn versions(
    db: &PgPool,
    organisation: &str,
    name: &str,
) -> anyhow::Result<Vec<SecretVersion>> {
    let rows = sqlx::query!(
        r#"SELECT version, set_at, set_by, disabled_at, disabled_by
           FROM org_secret_versions
           WHERE organisation = $1 AND name = $2 ORDER BY version DESC"#,
        organisation,
        name,
    )
    .fetch_all(db)
    .await
    .context("list secret versions")?;
    Ok(rows
        .into_iter()
        .map(|r| SecretVersion {
            version: r.version,
            set_at: r.set_at,
            set_by: r.set_by,
            disabled_at: r.disabled_at,
            disabled_by: r.disabled_by,
        })
        .collect())
}

/// The use policy, and whether `version` is disabled. `None` when the secret
/// is not active.
pub async fn access(
    db: &PgPool,
    organisation: &str,
    name: &str,
    version: i64,
) -> anyhow::Result<Option<(Vec<String>, bool)>> {
    let row = sqlx::query!(
        r#"SELECT s.policy, (v.disabled_at IS NOT NULL) AS "disabled!"
           FROM org_secrets s
           LEFT JOIN org_secret_versions v
             ON v.organisation = s.organisation AND v.name = s.name AND v.version = $3
           WHERE s.organisation = $1 AND s.name = $2 AND s.status = 'active'"#,
        organisation,
        name,
        version,
    )
    .fetch_optional(db)
    .await
    .context("read secret policy")?;
    Ok(row.map(|r| (r.policy, r.disabled)))
}

/// Destinations only: event-sink integrations live in Forage's database, which
/// forest-server cannot see.
pub async fn used_by(
    db: &PgPool,
    organisation: &str,
) -> anyhow::Result<HashMap<String, Vec<SecretUsage>>> {
    let rows = sqlx::query!(
        r#"SELECT name, metadata FROM destinations
           WHERE organisation = $1 AND metadata::text LIKE '%secret://%' ORDER BY name"#,
        organisation,
    )
    .fetch_all(db)
    .await
    .context("find destinations that use secrets")?;

    let mut uses: HashMap<String, Vec<SecretUsage>> = HashMap::new();
    for row in rows {
        let Ok(metadata) = serde_json::from_value::<HashMap<String, String>>(row.metadata) else {
            continue;
        };
        let mut keys: Vec<&String> = metadata.keys().collect();
        keys.sort();
        for key in keys {
            let Some(Ok(reference)) = SecretReference::parse(&metadata[key]) else {
                continue;
            };
            if reference.organisation != organisation {
                continue;
            }
            uses.entry(reference.name).or_default().push(SecretUsage {
                kind: "destination",
                name: row.name.clone(),
                key: key.clone(),
            });
        }
    }
    let event_sinks = EventSinks::new(PgEventSinks::new(db.clone()));
    for (secret, sink) in event_sinks.credential_uses(organisation).await? {
        uses.entry(secret).or_default().push(SecretUsage {
            kind: "event_sink",
            name: sink,
            key: "credential".into(),
        });
    }
    Ok(uses)
}
