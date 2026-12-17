use anyhow::{Context, Result};
use async_trait::async_trait;
use sqlx::{PgExecutor, PgPool, Row};
use uuid::Uuid;

use super::{BinaryMetadata, CueComponent, RegistryWriteModel, UploadInfo};

pub struct PgRegistryWrites(PgPool);

impl PgRegistryWrites {
    pub fn new(pool: PgPool) -> Self {
        Self(pool)
    }
}

#[async_trait]
impl RegistryWriteModel for PgRegistryWrites {
    async fn upload_organisation(&self, upload_id: Uuid) -> Result<Option<String>, sqlx::Error> {
        sqlx::query_scalar(
            "SELECT organisation FROM component_staging WHERE id = $1 AND status = 'staged'",
        )
        .bind(upload_id)
        .fetch_optional(&self.0)
        .await
    }

    async fn resolve_upload(&self, upload_id: Uuid) -> Result<UploadInfo> {
        let row = sqlx::query(
            "SELECT organisation, name FROM component_staging
             WHERE id = $1 AND status = 'staged'",
        )
        .bind(upload_id)
        .fetch_optional(&self.0)
        .await
        .context("resolve upload")?
        .with_context(|| format!("upload {} not found or already committed", upload_id))?;

        Ok(UploadInfo {
            organisation: row.get("organisation"),
            name: row.get("name"),
        })
    }

    async fn staging_version(&self, upload_id: Uuid) -> Result<String> {
        sqlx::query_scalar("SELECT version FROM component_staging WHERE id = $1")
            .bind(upload_id)
            .fetch_one(&self.0)
            .await
            .context("resolve version from staging")
    }

    async fn has_artifacts(&self, upload_id: Uuid) -> bool {
        has_artifacts(&self.0, upload_id).await
    }

    async fn cue_paths(&self, upload_id: Uuid) -> Result<Vec<String>> {
        let rows = sqlx::query(
            "SELECT file_path FROM component_files
             WHERE component_id = $1 AND file_path LIKE '%.cue'
             ORDER BY file_path",
        )
        .bind(upload_id)
        .fetch_all(&self.0)
        .await?;

        Ok(rows.into_iter().map(|row| row.get("file_path")).collect())
    }

    async fn cue_component(&self, upload_id: Uuid) -> Result<Option<CueComponent>> {
        let row = sqlx::query(
            "SELECT name, organisation, version FROM components WHERE id = $1
                 UNION ALL
                 SELECT name, organisation, version FROM component_staging WHERE id = $1
                 LIMIT 1",
        )
        .bind(upload_id)
        .fetch_optional(&self.0)
        .await?;

        Ok(row.map(|row| CueComponent {
            organisation: row.get("organisation"),
            name: row.get("name"),
            version: row.get("version"),
        }))
    }

    async fn record_binary(&self, metadata: BinaryMetadata<'_>) -> Result<()> {
        sqlx::query(
            "INSERT INTO component_artifacts (component_id, version, os, arch, sha256, size_bytes, storage_path)
             VALUES ($1, $2, $3, $4, $5, $6, $7)
             ON CONFLICT (component_id, version, os, arch)
             DO UPDATE SET sha256 = $5, size_bytes = $6, storage_path = $7, created_at = now()",
        )
        .bind(metadata.upload_id)
        .bind(metadata.version)
        .bind(metadata.os)
        .bind(metadata.arch)
        .bind(metadata.sha256)
        .bind(metadata.size_bytes)
        .bind(metadata.storage_path)
        .execute(&self.0)
        .await
        .context("record artifact metadata")?;

        Ok(())
    }
}

pub(crate) async fn has_artifacts<'e>(db: impl PgExecutor<'e>, upload_id: Uuid) -> bool {
    sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM component_artifacts WHERE component_id = $1)")
        .bind(upload_id)
        .fetch_one(db)
        .await
        .unwrap_or(false)
}
