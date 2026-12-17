use anyhow::{Context, Result};
use sqlx::PgConnection;
use uuid::Uuid;

use super::ComponentRows;
use crate::repositories::registry_writes::has_artifacts;

impl ComponentRows {
    pub(super) async fn commit(
        conn: &mut PgConnection,
        upload_id: Uuid,
        organisation: &str,
        name: &str,
        version: &str,
    ) -> Result<()> {
        let has_artifacts = has_artifacts(&mut *conn, upload_id).await;

        let staged_shape: Option<String> =
            sqlx::query_scalar("SELECT shape FROM component_staging WHERE id = $1")
                .bind(upload_id)
                .fetch_one(&mut *conn)
                .await
                .unwrap_or(None);

        let kind = match staged_shape.as_deref() {
            Some("tool_external") => "external",
            _ if has_artifacts => "binary",
            _ => "files",
        };
        let shape = staged_shape.as_deref().unwrap_or("component");

        sqlx::query(
            "INSERT INTO components (id, name, organisation, version, kind, shape)
                         VALUES ($1, $2, $3, $4, $5, $6)
                         ON CONFLICT (name, organisation, version)
                         DO UPDATE SET kind = $5, shape = $6, updated = now()",
        )
        .bind(upload_id)
        .bind(name)
        .bind(organisation)
        .bind(version)
        .bind(kind)
        .bind(shape)
        .execute(&mut *conn)
        .await
        .context("upsert component projection")?;

        sqlx::query(
            "UPDATE component_staging SET status = 'committed', updated = now()
                         WHERE id = $1 AND status = 'staged'",
        )
        .bind(upload_id)
        .execute(conn)
        .await
        .context("update staging status")?;

        Ok(())
    }

    pub(super) async fn unpublish(
        conn: &mut PgConnection,
        organisation: &str,
        name: &str,
        version: &str,
    ) -> Result<()> {
        sqlx::query(
            "DELETE FROM components
                         WHERE organisation = $1 AND name = $2 AND version = $3",
        )
        .bind(organisation)
        .bind(name)
        .bind(version)
        .execute(conn)
        .await
        .context("delete unpublished component projection")?;

        Ok(())
    }
}
