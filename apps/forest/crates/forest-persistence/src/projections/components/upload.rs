use anyhow::{Context, Result};
use sqlx::PgConnection;
use uuid::Uuid;

use super::ComponentRows;

impl ComponentRows {
    pub(super) async fn begin(
        conn: &mut PgConnection,
        upload_id: Uuid,
        organisation: &str,
        name: &str,
        version: &str,
    ) -> Result<()> {
        sqlx::query(
            "INSERT INTO component_staging (id, name, organisation, version, status)
                         VALUES ($1, $2, $3, $4, 'staged')
                         ON CONFLICT (name, organisation, version)
                         DO UPDATE SET id = $1, status = 'staged', updated = now()",
        )
        .bind(upload_id)
        .bind(name)
        .bind(organisation)
        .bind(version)
        .execute(conn)
        .await
        .context("insert staging projection")?;

        Ok(())
    }

    pub(super) async fn file(
        conn: &mut PgConnection,
        upload_id: Uuid,
        file_path: &str,
    ) -> Result<()> {
        sqlx::query(
            "INSERT INTO component_files (component_id, file_path, file_content)
                         VALUES ($1, $2, ''::bytea)",
        )
        .bind(upload_id)
        .bind(file_path)
        .execute(conn)
        .await
        .context("insert component file metadata")?;

        Ok(())
    }

    pub(super) async fn abort(conn: &mut PgConnection, upload_id: Uuid) -> Result<()> {
        sqlx::query(
            "UPDATE component_staging SET status = 'aborted', updated = now()
                         WHERE id = $1 AND status = 'staged'",
        )
        .bind(upload_id)
        .execute(conn)
        .await
        .context("mark staging row aborted")?;

        Ok(())
    }

    pub(super) async fn manifest(
        conn: &mut PgConnection,
        upload_id: Uuid,
        json: &str,
        hash: &str,
        shape: &str,
    ) -> Result<()> {
        sqlx::query(
            "INSERT INTO component_manifests (component_id, version, manifest_json, manifest_hash)
                         SELECT $1, cs.version, $2::jsonb, $3
                         FROM component_staging cs WHERE cs.id = $1
                         ON CONFLICT (component_id, version)
                         DO UPDATE SET manifest_json = $2::jsonb, manifest_hash = $3, created_at = now()",
        )
        .bind(upload_id)
        .bind(json)
        .bind(hash)
        .execute(&mut *conn)
        .await
        .context("publish manifest")?;

        sqlx::query("UPDATE component_staging SET shape = $1 WHERE id = $2")
            .bind(shape)
            .bind(upload_id)
            .execute(conn)
            .await
            .context("update staging shape")?;

        Ok(())
    }
}
