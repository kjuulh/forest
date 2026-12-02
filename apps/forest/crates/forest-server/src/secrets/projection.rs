use anyhow::Context;
use sqlx::{PgConnection, PgPool};

use super::SecretMetadata;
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
            sqlx::query!(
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
            .execute(conn)
            .await
            .context("project secret set")?;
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
            sqlx::query!(
                r#"UPDATE org_secrets
                   SET status = 'deleted', updated_at = $3, updated_by = $4, stream_version = $5
                   WHERE organisation = $1 AND name = $2 AND stream_version < $5"#,
                organisation,
                name,
                at,
                deleted_by,
                stream_version,
            )
            .execute(conn)
            .await
            .context("project secret delete")?;
        }
    }
    Ok(())
}

pub async fn list(db: &PgPool, organisation: &str) -> anyhow::Result<Vec<SecretMetadata>> {
    let rows = sqlx::query!(
        r#"SELECT organisation, name, version, created_at, updated_at, updated_by
           FROM org_secrets WHERE organisation = $1 AND status = 'active' ORDER BY name"#,
        organisation,
    )
    .fetch_all(db)
    .await
    .context("list secrets")?;

    Ok(rows
        .into_iter()
        .map(|r| SecretMetadata {
            organisation: r.organisation,
            name: r.name,
            version: r.version,
            created_at: r.created_at,
            updated_at: r.updated_at,
            updated_by: r.updated_by,
        })
        .collect())
}

pub async fn get(
    db: &PgPool,
    organisation: &str,
    name: &str,
) -> anyhow::Result<Option<SecretMetadata>> {
    let row = sqlx::query!(
        r#"SELECT organisation, name, version, created_at, updated_at, updated_by
           FROM org_secrets WHERE organisation = $1 AND name = $2 AND status = 'active'"#,
        organisation,
        name,
    )
    .fetch_optional(db)
    .await
    .context("get secret")?;

    Ok(row.map(|r| SecretMetadata {
        organisation: r.organisation,
        name: r.name,
        version: r.version,
        created_at: r.created_at,
        updated_at: r.updated_at,
        updated_by: r.updated_by,
    }))
}
