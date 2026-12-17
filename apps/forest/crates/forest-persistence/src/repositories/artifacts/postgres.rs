use anyhow::Context;
use async_trait::async_trait;
use forest_domain::artifacts::uses_native_asset_codec;
use sqlx::PgPool;
use uuid::Uuid;

use super::{
    ArtifactFileMetadata, ArtifactPath, ArtifactRepository, NewArtifactFile, StagedDeploymentFile,
};
use crate::repositories::release_intents;

pub struct PgArtifacts(PgPool);

impl PgArtifacts {
    pub fn new(pool: PgPool) -> Self {
        Self(pool)
    }
}

#[async_trait]
impl ArtifactRepository for PgArtifacts {
    async fn create_staging(
        &self,
        id: &Uuid,
        actor_id: Uuid,
        actor_type: &str,
    ) -> anyhow::Result<()> {
        sqlx::query!(
            r#"
                INSERT INTO artifact_staging
                (
                    artifact_id,
                    actor_id,
                    actor_type
                )
                VALUES
                (
                    $1,
                    $2,
                    $3
                )
            "#,
            id,
            actor_id,
            actor_type
        )
        .execute(&self.0)
        .await
        .context("create staging entry")?;
        Ok(())
    }

    async fn insert_blob(&self, content: &str) -> sqlx::Result<Uuid> {
        Ok(sqlx::query!(
            r#"
                INSERT INTO blob_storage (
                    content
                ) VALUES (
                    $1
                ) RETURNING id
            "#,
            content
        )
        .fetch_one(&self.0)
        .await?
        .id)
    }

    async fn insert_file(
        &self,
        id: &Uuid,
        file: &NewArtifactFile<'_>,
        blob_id: Uuid,
    ) -> sqlx::Result<()> {
        sqlx::query!(
            r#"
                INSERT INTO artifact_files (
                    artifact_staging_id,
                    env,
                    destination,
                    file_name,
                    file_content,
                    category
                ) VALUES (
                    $1,
                    $2,
                    $3,
                    $4,
                    $5,
                    $6
                )
            "#,
            id,
            file.env,
            file.destination,
            file.name,
            blob_id,
            file.category
        )
        .execute(&self.0)
        .await?;
        Ok(())
    }

    async fn staging_id(&self, id: &Uuid) -> anyhow::Result<Uuid> {
        Ok(
            sqlx::query!("SELECT artifact_id FROM artifacts WHERE id = $1", id)
                .fetch_one(&self.0)
                .await
                .context("get artifact id")?
                .artifact_id,
        )
    }

    async fn deployment_files(&self, id: &Uuid, env: &str) -> anyhow::Result<Vec<ArtifactPath>> {
        Ok(sqlx::query_as!(
            ArtifactPath,
            "SELECT file_name, env, destination
             FROM artifact_files
             WHERE artifact_staging_id = $1 AND env = $2 AND category = 'deployment'",
            id,
            env
        )
        .fetch_all(&self.0)
        .await?)
    }

    async fn spec_files(&self, id: &Uuid) -> anyhow::Result<Vec<ArtifactPath>> {
        Ok(sqlx::query_as!(
            ArtifactPath,
            "SELECT file_name, env, destination
             FROM artifact_files
             WHERE artifact_staging_id = $1 AND category = 'spec'",
            id
        )
        .fetch_all(&self.0)
        .await?)
    }

    async fn files(
        &self,
        id: &Uuid,
        category: Option<&str>,
    ) -> anyhow::Result<Vec<ArtifactFileMetadata>> {
        sqlx::query_as!(
            ArtifactFileMetadata,
            r#"
                SELECT file_name, category, env, destination
                FROM artifact_files
                WHERE artifact_staging_id = $1
                  AND ($2::text IS NULL OR category = $2)
                ORDER BY category, file_name
            "#,
            id,
            category
        )
        .fetch_all(&self.0)
        .await
        .context("get artifact file metadata")
    }

    async fn commit(&self, id: &Uuid) -> anyhow::Result<Uuid> {
        Ok(sqlx::query!(
            "
                INSERT INTO artifacts (
                    artifact_id
                ) VALUES (
                    $1
                ) RETURNING id
            ",
            id
        )
        .fetch_one(&self.0)
        .await
        .context("failed to commit artifact")?
        .id)
    }

    async fn blob_content(&self, id: &Uuid, file_name: &str) -> Option<String> {
        sqlx::query_scalar!(
            "SELECT blob.content
             FROM artifact_files file
             JOIN blob_storage blob ON file.file_content = blob.id
             WHERE file.artifact_staging_id = $1 AND file.file_name = $2",
            id,
            file_name
        )
        .fetch_optional(&self.0)
        .await
        .ok()
        .flatten()
        .flatten()
    }

    async fn staged_deployment(&self, id: &Uuid) -> anyhow::Result<Vec<StagedDeploymentFile>> {
        sqlx::query_as!(
            StagedDeploymentFile,
            r#"SELECT f.file_name, f.env, f.destination, blob.content
               FROM artifact_files f
               JOIN blob_storage blob ON blob.id = f.file_content
               WHERE f.artifact_staging_id = $1 AND f.category = 'deployment'"#,
            id
        )
        .fetch_all(&self.0)
        .await
        .context("read the staged deployment files")
    }

    async fn update_attribution(
        &self,
        id: &Uuid,
        file_name: &str,
        env: &str,
        destination: &str,
    ) -> anyhow::Result<()> {
        sqlx::query!(
            "UPDATE artifact_files SET env = $3, destination = $4, updated = now()
                 WHERE artifact_staging_id = $1 AND file_name = $2 AND category = 'deployment'",
            id,
            file_name,
            env,
            destination
        )
        .execute(&self.0)
        .await
        .context("correct a deployment file's env/destination")?;
        Ok(())
    }

    async fn execution_uses_native_codec(
        &self,
        release: Uuid,
        artifact: Uuid,
    ) -> anyhow::Result<bool> {
        release_intents::require_replayable(&self.0, artifact).await?;
        let job = release_intents::execution(&self.0, release, artifact).await?;
        Ok(uses_native_asset_codec(job.source_codec.as_deref()))
    }
}
