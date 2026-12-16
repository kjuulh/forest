use std::{
    fmt::Display,
    path::PathBuf,
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use anyhow::Context;
use sqlx::PgPool;

use crate::{actor::Actor, state::State};

#[derive(Clone)]
pub struct ArtifactStagingRegistry {
    db: PgPool,
    object_store: crate::object_store::ObjectStore,
    routes: forest_domain::native_route::Catalog,
}

impl ArtifactStagingRegistry {
    pub async fn create_staging_entry(&self, actor: &Actor) -> anyhow::Result<StagingArtifactID> {
        let id = StagingArtifactID::new();
        let actor_id = actor.actor_id();
        let actor_type = actor.actor_type();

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
            id.id(),
            actor_id,
            actor_type,
        )
        .execute(&self.db)
        .await
        .context("create staging entry")?;

        Ok(id)
    }

    pub async fn upload_file(
        &self,
        id: &StagingArtifactID,
        file_name: &str,
        file_content: &str,
        env: &str,
        destination: &str,
        category: &str,
    ) -> anyhow::Result<()> {
        let s3_key =
            crate::object_store::keys::artifact_file_by_name(&id.id().to_string(), file_name);
        self.object_store
            .put(&s3_key, file_content.as_bytes())
            .await
            .context("store artifact file in S3")?;

        let blob_entry = sqlx::query!(
            r#"
                INSERT INTO blob_storage (
                    content
                ) VALUES (
                    $1
                ) RETURNING id
            "#,
            file_content
        )
        .fetch_one(&self.db)
        .await;

        let blob_id = match blob_entry {
            Ok(entry) => entry.id,
            Err(e) => {
                tracing::warn!("DB write failed after S3 upload, cleaning up: {e:#}");
                let _ = self.object_store.delete(&s3_key).await;
                return Err(e.into());
            }
        };

        let insert_result = sqlx::query!(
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
            id.id(),
            env,
            destination,
            file_name,
            blob_id,
            category
        )
        .execute(&self.db)
        .await;

        if let Err(e) = insert_result {
            tracing::warn!("DB write failed after S3 upload, cleaning up: {e:#}");
            let _ = self.object_store.delete(&s3_key).await;
            return Err(e).context("create artifact file");
        }

        Ok(())
    }

    /// Verify the actual in-memory bytes before the first file is returned to either
    /// executor. A staging object may have changed since scheduler admission.
    pub async fn execution_files(
        &self,
        release: uuid::Uuid,
        artifact: uuid::Uuid,
        env: &str,
    ) -> anyhow::Result<Vec<(PathBuf, String)>> {
        Ok(self.execution_deployment(release, artifact, env).await?.0)
    }

    /// Opaque inputs require a verified deployment inventory.
    pub(crate) async fn execution_deployment(
        &self,
        release: uuid::Uuid,
        artifact: uuid::Uuid,
        env: &str,
    ) -> anyhow::Result<(Vec<(PathBuf, String)>, bool)> {
        if let Some(bound) =
            forest_persistence::repositories::github_source::execution(&self.db, release, artifact)
                .await?
        {
            anyhow::ensure!(
                env == bound.deployment.environment,
                "wrong GitHub deployment environment"
            );
            let files = self
                .read_artifact_files(&artifact, Some("deployment"), true)
                .await?;
            bound.deployment.verify_files(files.iter().map(|f| {
                (
                    f.file_name.as_str(),
                    f.env.as_str(),
                    f.destination.as_str(),
                    f.content.as_str(),
                )
            }))?;
            return Ok((
                files
                    .into_iter()
                    .map(|f| (PathBuf::from(f.file_name), f.content))
                    .collect(),
                true,
            ));
        }
        let (project, receipt) =
            forest_persistence::native_route::execution_receipt(&self.db, release, artifact)
                .await?;
        let Some(receipt) = receipt else {
            let files = self.get_files_for_release(&artifact, project, env).await?;
            return Ok((files, false));
        };
        let route = self.routes.execution_route(artifact, env, &receipt)?;
        if route.intake().is_some() {
            return Err(forest_domain::native_route::Refused(
                "intake cannot use the normal executor",
            )
            .into());
        }
        let files = self.verified_deployment(artifact, route).await?;
        let files = files
            .into_iter()
            .map(|f| (PathBuf::from(f.file_name), f.content))
            .collect();
        Ok((files, true))
    }

    pub(crate) async fn intake_route(
        &self,
        release: uuid::Uuid,
        artifact: uuid::Uuid,
        env: &str,
    ) -> anyhow::Result<&forest_domain::native_route::Route> {
        let (_, receipt) =
            forest_persistence::native_route::execution_receipt(&self.db, release, artifact)
                .await?;
        let receipt = receipt.context("missing intake receipt")?;
        Ok(self.routes.execution_route(artifact, env, &receipt)?)
    }

    /// The intake copy fence compares storage bytes irrespective of file names.
    /// Keep the route and reader approvals on raw hashes, but freeze the canonical
    /// wire hash for that comparison, including when a copy renames the ZIP.
    pub(crate) async fn verified_copy_pins(
        &self,
        artifact: uuid::Uuid,
        route: &forest_domain::native_route::Route,
    ) -> anyhow::Result<Vec<(String, String)>> {
        use sha2::{Digest, Sha256};

        let files = self.verified_deployment(artifact, route).await?;
        let mut pins = Vec::new();
        if route.intake().is_some() {
            for file in files {
                if let Some(name) = forest_manifest::native_asset::deployment_zip(&file.file_name) {
                    pins.push((name.into(), format!("{:x}", Sha256::digest(&file.content))));
                }
            }
        }
        Ok(pins)
    }

    pub(crate) async fn verified_deployment(
        &self,
        artifact: uuid::Uuid,
        route: &forest_domain::native_route::Route,
    ) -> anyhow::Result<Vec<ArtifactFileEntry>> {
        let files = self
            .read_artifact_files(&artifact, Some("deployment"), true)
            .await?;
        route.verify_files(files.iter().map(|f| {
            (
                f.file_name.as_str(),
                f.env.as_str(),
                f.destination.as_str(),
                f.content.as_str(),
            )
        }))?;
        Ok(files)
    }

    pub async fn get_files_for_release(
        &self,
        id: &uuid::Uuid,
        project: uuid::Uuid,
        env: &str,
    ) -> anyhow::Result<Vec<(PathBuf, String)>> {
        let rec = sqlx::query!("SELECT artifact_id FROM artifacts WHERE id = $1", id)
            .fetch_one(&self.db)
            .await
            .context("get artifact id")?;
        let artifact_id = rec.artifact_id;
        let scope = forest_persistence::native_route::require_unconsumed(
            &self.db,
            artifact_id,
            Some(project),
        )
        .await?;

        let recs = sqlx::query!(
            "SELECT file_name, env, destination
             FROM artifact_files
             WHERE artifact_staging_id = $1 AND env = $2 AND category = 'deployment'",
            artifact_id,
            env
        )
        .fetch_all(&self.db)
        .await?;

        let mut result = Vec::new();
        for r in recs {
            if let Some(content) = self
                .file_content(&artifact_id, &r.env, &r.destination, &r.file_name)
                .await
            {
                result.push((PathBuf::from(r.file_name), content));
            }
        }
        if let Some(org) = scope {
            use sha2::{Digest, Sha256};
            let hashes: Vec<_> = result
                .iter()
                .map(|(_, content)| format!("{:x}", Sha256::digest(content)))
                .collect();
            forest_persistence::native_route::reject_intake_copy(
                &self.db,
                &org,
                artifact_id,
                Some(&hashes),
            )
            .await?;
        }
        Ok(result)
    }

    pub async fn get_spec_files(&self, id: &uuid::Uuid) -> anyhow::Result<Vec<(PathBuf, String)>> {
        let rec = sqlx::query!("SELECT artifact_id FROM artifacts WHERE id = $1", id)
            .fetch_one(&self.db)
            .await
            .context("get artifact id")?;
        let artifact_id = rec.artifact_id;

        let recs = sqlx::query!(
            "SELECT file_name, env, destination
             FROM artifact_files
             WHERE artifact_staging_id = $1 AND category = 'spec'",
            artifact_id
        )
        .fetch_all(&self.db)
        .await?;

        let mut result = Vec::new();
        for r in recs {
            if let Some(content) = self
                .file_content(&artifact_id, &r.env, &r.destination, &r.file_name)
                .await
            {
                result.push((PathBuf::from(r.file_name), content));
            }
        }
        Ok(result)
    }

    pub async fn get_artifact_files(
        &self,
        artifact_id: &uuid::Uuid,
        category: Option<&str>,
    ) -> anyhow::Result<Vec<ArtifactFileEntry>> {
        self.read_artifact_files(artifact_id, category, false).await
    }

    async fn read_artifact_files(
        &self,
        artifact_id: &uuid::Uuid,
        category: Option<&str>,
        require_content: bool,
    ) -> anyhow::Result<Vec<ArtifactFileEntry>> {
        let rec = sqlx::query!(
            "SELECT artifact_id FROM artifacts WHERE id = $1",
            artifact_id
        )
        .fetch_one(&self.db)
        .await
        .context("get artifact id")?;
        let staging_id = rec.artifact_id;

        let recs = sqlx::query!(
            r#"
                SELECT file_name, category, env, destination
                FROM artifact_files
                WHERE artifact_staging_id = $1
                  AND ($2::text IS NULL OR category = $2)
                ORDER BY category, file_name
            "#,
            staging_id,
            category,
        )
        .fetch_all(&self.db)
        .await
        .context("get artifact file metadata")?;

        let mut entries = Vec::new();
        for r in recs {
            let content = self
                .file_content(&staging_id, &r.env, &r.destination, &r.file_name)
                .await;
            let content = if require_content {
                content.ok_or(forest_domain::native_route::Refused(
                    "missing deployment bytes",
                ))?
            } else {
                content.unwrap_or_default()
            };

            entries.push(ArtifactFileEntry {
                file_name: r.file_name,
                category: r.category,
                env: r.env,
                destination: r.destination,
                content,
            });
        }
        Ok(entries)
    }

    pub async fn commit_staging(&self, id: &StagingArtifactID) -> anyhow::Result<ArtifactID> {
        // Refuse re-publication before touching file attribution. An alias
        // created before or concurrently with intake is fenced at admission.
        forest_persistence::native_route::require_unconsumed(&self.db, *id.id(), None).await?;
        if let Err(e) = self.reattribute_deployment_files(id).await {
            return Err(e.context("attribute this artifact's deployment files"));
        }

        let rec = sqlx::query!(
            "
                INSERT INTO artifacts (
                    artifact_id
                ) VALUES (
                    $1
                ) RETURNING id
            ",
            id.id()
        )
        .fetch_one(&self.db)
        .await
        .context("failed to commit artifact")?;

        Ok(rec.id)
    }
}

pub struct ArtifactFileEntry {
    pub file_name: String,
    pub category: String,
    pub env: String,
    pub destination: String,
    pub content: String,
}

pub struct StagingArtifactID {
    id: uuid::Uuid,
    created: SystemTime,
}

impl Default for StagingArtifactID {
    fn default() -> Self {
        Self::new()
    }
}

impl StagingArtifactID {
    pub fn new() -> Self {
        Self {
            id: uuid::Uuid::new_v4(),
            created: std::time::SystemTime::now(),
        }
    }

    pub fn created(&self) -> &SystemTime {
        &self.created
    }

    pub fn id(&self) -> &uuid::Uuid {
        &self.id
    }
}

impl TryFrom<String> for StagingArtifactID {
    type Error = anyhow::Error;

    fn try_from(value: String) -> Result<Self, Self::Error> {
        value.as_str().try_into()
    }
}

impl TryFrom<&str> for StagingArtifactID {
    type Error = anyhow::Error;

    fn try_from(value: &str) -> Result<Self, Self::Error> {
        let Some((start, end)) = value.split_once(".") else {
            anyhow::bail!("id contains no '.' seperator")
        };

        Ok(Self {
            id: end
                .parse::<uuid::Uuid>()
                .context("failed to parsed id as uuid (v4)")?,
            created: SystemTime::UNIX_EPOCH
                .checked_add(Duration::from_secs(
                    start
                        .parse::<u64>()
                        .context("failed to parse timestamp as unsigned int 64")?,
                ))
                .context("time is not valid")?,
        })
    }
}

impl Display for StagingArtifactID {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_fmt(format_args!(
            "{}.{}",
            self.created
                .duration_since(UNIX_EPOCH)
                .expect("to be able to get timestamp")
                .as_secs(),
            self.id
        ))
    }
}

pub type ArtifactID = uuid::Uuid;

pub trait ArtifactStagingRegistryState {
    fn artifact_staging_registry(&self) -> ArtifactStagingRegistry;
}

impl ArtifactStagingRegistryState for State {
    fn artifact_staging_registry(&self) -> ArtifactStagingRegistry {
        ArtifactStagingRegistry {
            db: self.db.clone(),
            object_store: self.object_store.clone(),
            routes: self.config.native_routes.clone(),
        }
    }
}

impl ArtifactStagingRegistry {
    async fn file_content(
        &self,
        staging_id: &uuid::Uuid,
        env: &str,
        destination: &str,
        file_name: &str,
    ) -> Option<String> {
        let id = staging_id.to_string();

        let current = crate::object_store::keys::artifact_file_by_name(&id, file_name);
        if let Ok(bytes) = self.object_store.get(&current).await {
            return Some(String::from_utf8_lossy(&bytes).to_string());
        }

        let legacy = crate::object_store::keys::artifact_file(&id, env, destination, file_name);
        if let Ok(bytes) = self.object_store.get(&legacy).await {
            return Some(String::from_utf8_lossy(&bytes).to_string());
        }

        sqlx::query_scalar!(
            "SELECT blob.content
             FROM artifact_files file
             JOIN blob_storage blob ON file.file_content = blob.id
             WHERE file.artifact_staging_id = $1 AND file.file_name = $2",
            staging_id,
            file_name,
        )
        .fetch_optional(&self.db)
        .await
        .ok()
        .flatten()
        .flatten()
    }
}

impl ArtifactStagingRegistry {
    async fn reattribute_deployment_files(&self, id: &StagingArtifactID) -> anyhow::Result<()> {
        use crate::services::destination_selector;

        let rows = sqlx::query!(
            r#"SELECT f.file_name, f.env, f.destination, blob.content
               FROM artifact_files f
               JOIN blob_storage blob ON blob.id = f.file_content
               WHERE f.artifact_staging_id = $1 AND f.category = 'deployment'"#,
            id.id(),
        )
        .fetch_all(&self.db)
        .await
        .context("read the staged deployment files")?;

        if rows.is_empty() {
            return Ok(());
        }

        let files: Vec<(PathBuf, String)> = rows
            .iter()
            .map(|r| {
                (
                    PathBuf::from(&r.file_name),
                    r.content.clone().unwrap_or_default(),
                )
            })
            .collect();

        let items = destination_selector::parse_items(&files)?;
        if items.is_empty() {
            return Ok(());
        }

        let current: std::collections::HashMap<&str, (&str, &str)> = rows
            .iter()
            .map(|r| {
                (
                    r.file_name.as_str(),
                    (r.env.as_str(), r.destination.as_str()),
                )
            })
            .collect();

        for (file_name, env, destination) in destination_selector::attribute_files(&files, &items) {
            if current.get(file_name) == Some(&(env.as_str(), destination.as_str())) {
                continue;
            }

            sqlx::query!(
                "UPDATE artifact_files SET env = $3, destination = $4, updated = now()
                 WHERE artifact_staging_id = $1 AND file_name = $2 AND category = 'deployment'",
                id.id(),
                file_name,
                env,
                destination,
            )
            .execute(&self.db)
            .await
            .context("correct a deployment file's env/destination")?;

            tracing::debug!(
                file_name,
                env,
                destination,
                "corrected a deployment file's attribution from its item record"
            );
        }

        Ok(())
    }
}
