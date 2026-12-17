use crate::event_store::EventStoreExt;
use anyhow::Context;
use mire::EventStore;
use sqlx::{PgPool, Row};
use uuid::Uuid;

use crate::domains::component::{self, ComponentAggregate};

fn shape_to_str(s: forest_manifest::ComponentShape) -> &'static str {
    match s {
        forest_manifest::ComponentShape::Component => "component",
        forest_manifest::ComponentShape::HybridComponent => "hybrid_component",
        forest_manifest::ComponentShape::ToolBinary => "tool_binary",
        forest_manifest::ComponentShape::ToolExternal => "tool_external",
    }
}

struct UploadInfo {
    organisation: String,
    name: String,
}

#[derive(Clone)]
pub struct ComponentService {
    event_store: EventStore,
    db: PgPool,
    object_store: forest_infrastructure::ports::object_store::ObjectStore,
}

impl ComponentService {
    pub fn new(
        event_store: EventStore,
        db: PgPool,
        object_store: forest_infrastructure::ports::object_store::ObjectStore,
    ) -> Self {
        Self {
            event_store,
            db,
            object_store,
        }
    }

    pub async fn begin_upload(
        &self,
        organisation: &str,
        name: &str,
        version: &str,
    ) -> anyhow::Result<Uuid> {
        let key = component::stream_key(organisation, name);
        let mut root = self
            .event_store
            .load_or_default::<ComponentAggregate>(&key)
            .await?;

        let upload_id = ComponentAggregate::begin_upload(&mut root, organisation, name, version)?;

        let org = organisation.to_string();
        let name_owned = name.to_string();
        let version_owned = version.to_string();

        self.event_store
            .save_with(&mut root, move |tx| {
                Box::pin(async move {
                    sqlx::query(
                        "INSERT INTO component_staging (id, name, organisation, version, status)
                         VALUES ($1, $2, $3, $4, 'staged')
                         ON CONFLICT (name, organisation, version)
                         DO UPDATE SET id = $1, status = 'staged', updated = now()",
                    )
                    .bind(upload_id)
                    .bind(&name_owned)
                    .bind(&org)
                    .bind(&version_owned)
                    .execute(&mut **tx)
                    .await
                    .context("insert staging projection")?;
                    Ok(())
                })
            })
            .await?;

        Ok(upload_id)
    }

    pub async fn upload_file(
        &self,
        upload_id: Uuid,
        file_path: &str,
        file_content: &[u8],
    ) -> anyhow::Result<()> {
        let info = self.resolve_upload(upload_id).await?;
        let key = component::stream_key(&info.organisation, &info.name);

        let mut root = self
            .event_store
            .load_or_default::<ComponentAggregate>(&key)
            .await?;

        ComponentAggregate::upload_file(&mut root, upload_id, file_path)?;

        let version: String =
            sqlx::query_scalar("SELECT version FROM component_staging WHERE id = $1")
                .bind(upload_id)
                .fetch_one(&self.db)
                .await
                .context("resolve version from staging")?;

        let s3_key = forest_infrastructure::ports::object_store::keys::component_file(
            &info.organisation,
            &info.name,
            &version,
            file_path,
        );
        self.object_store
            .put(&s3_key, file_content)
            .await
            .context("store component file in S3")?;

        let file_path_owned = file_path.to_string();

        let db_result = self
            .event_store
            .save_with(&mut root, move |tx| {
                Box::pin(async move {
                    sqlx::query(
                        "INSERT INTO component_files (component_id, file_path, file_content)
                         VALUES ($1, $2, ''::bytea)",
                    )
                    .bind(upload_id)
                    .bind(&file_path_owned)
                    .execute(&mut **tx)
                    .await
                    .context("insert component file metadata")?;
                    Ok(())
                })
            })
            .await;

        if let Err(e) = &db_result {
            tracing::warn!("DB write failed after S3 upload, cleaning up S3 object: {e:#}");
            let _ = self.object_store.delete(&s3_key).await;
        }

        db_result?;
        Ok(())
    }

    pub async fn unpublish_version(
        &self,
        organisation: &str,
        name: &str,
        version: &str,
        actor: &str,
        reason: Option<&str>,
    ) -> anyhow::Result<bool> {
        let key = component::stream_key(organisation, name);
        let mut root = self
            .event_store
            .load_or_default::<ComponentAggregate>(&key)
            .await?;

        let reason = reason.map(|r| {
            if r.len() > 1024 {
                r[..1024].to_string()
            } else {
                r.to_string()
            }
        });

        let recorded =
            ComponentAggregate::unpublish_version(&mut root, version, actor, reason.as_deref())?;

        if !recorded {
            return Ok(false);
        }

        let org = organisation.to_string();
        let name_owned = name.to_string();
        let version_owned = version.to_string();

        self.event_store
            .save_with(&mut root, move |tx| {
                Box::pin(async move {
                    sqlx::query(
                        "DELETE FROM components
                         WHERE organisation = $1 AND name = $2 AND version = $3",
                    )
                    .bind(&org)
                    .bind(&name_owned)
                    .bind(&version_owned)
                    .execute(&mut **tx)
                    .await
                    .context("delete unpublished component projection")?;
                    Ok(())
                })
            })
            .await?;

        Ok(true)
    }

    pub async fn abort_upload(&self, upload_id: Uuid, reason: &str) -> anyhow::Result<()> {
        let info = match self.resolve_upload(upload_id).await {
            Ok(i) => i,
            Err(_) => return Ok(()),
        };

        let key = component::stream_key(&info.organisation, &info.name);
        let mut root = self
            .event_store
            .load_or_default::<ComponentAggregate>(&key)
            .await?;

        let reason = if reason.len() > 256 {
            &reason[..256]
        } else {
            reason
        };

        ComponentAggregate::abort_upload(&mut root, upload_id, reason)?;

        if root.pending_count() == 0 {
            return Ok(());
        }

        self.event_store
            .save_with(&mut root, move |tx| {
                Box::pin(async move {
                    sqlx::query(
                        "UPDATE component_staging SET status = 'aborted', updated = now()
                         WHERE id = $1 AND status = 'staged'",
                    )
                    .bind(upload_id)
                    .execute(&mut **tx)
                    .await
                    .context("mark staging row aborted")?;
                    Ok(())
                })
            })
            .await?;

        Ok(())
    }

    pub async fn commit_upload(&self, upload_id: Uuid) -> anyhow::Result<()> {
        let info = self.resolve_upload(upload_id).await?;
        let key = component::stream_key(&info.organisation, &info.name);

        let has_binary_artifacts: bool = sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM component_artifacts WHERE component_id = $1)",
        )
        .bind(upload_id)
        .fetch_one(&self.db)
        .await
        .unwrap_or(false);

        let mut root = self
            .event_store
            .load_or_default::<ComponentAggregate>(&key)
            .await?;

        let version =
            ComponentAggregate::publish_version(&mut root, upload_id, has_binary_artifacts)?;

        let org = info.organisation;
        let name = info.name;

        let org_for_oci = org.clone();
        let name_for_oci = name.clone();
        let version_for_oci = version.clone();

        self.event_store
            .save_with(&mut root, move |tx| {
                Box::pin(async move {
                    let has_artifacts: bool = sqlx::query_scalar(
                        "SELECT EXISTS(SELECT 1 FROM component_artifacts WHERE component_id = $1)",
                    )
                    .bind(upload_id)
                    .fetch_one(&mut **tx)
                    .await
                    .unwrap_or(false);

                    let staged_shape: Option<String> =
                        sqlx::query_scalar("SELECT shape FROM component_staging WHERE id = $1")
                            .bind(upload_id)
                            .fetch_one(&mut **tx)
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
                    .bind(&name)
                    .bind(&org)
                    .bind(&version)
                    .bind(kind)
                    .bind(shape)
                    .execute(&mut **tx)
                    .await
                    .context("upsert component projection")?;

                    sqlx::query(
                        "UPDATE component_staging SET status = 'committed', updated = now()
                         WHERE id = $1 AND status = 'staged'",
                    )
                    .bind(upload_id)
                    .execute(&mut **tx)
                    .await
                    .context("update staging status")?;

                    Ok(())
                })
            })
            .await?;

        let cue_files = self.get_cue_files(upload_id).await?;
        if !cue_files.is_empty() {
            if let Err(e) = crate::oci_registry::publish_cue_module(
                &self.object_store,
                &org_for_oci,
                &name_for_oci,
                &version_for_oci,
                cue_files,
            )
            .await
            {
                tracing::warn!("failed to publish CUE module as OCI artifact: {e:#}");
            }
        }

        Ok(())
    }

    async fn get_cue_files(&self, component_id: Uuid) -> anyhow::Result<Vec<(String, Vec<u8>)>> {
        let rows = sqlx::query(
            "SELECT file_path FROM component_files
             WHERE component_id = $1 AND file_path LIKE '%.cue'
             ORDER BY file_path",
        )
        .bind(component_id)
        .fetch_all(&self.db)
        .await?;

        let mut files = Vec::new();
        for row in rows {
            use sqlx::Row;
            let path: String = row.get("file_path");

            let comp = sqlx::query(
                "SELECT name, organisation, version FROM components WHERE id = $1
                 UNION ALL
                 SELECT name, organisation, version FROM component_staging WHERE id = $1
                 LIMIT 1",
            )
            .bind(component_id)
            .fetch_optional(&self.db)
            .await?;

            if let Some(comp) = comp {
                let org: String = comp.get("organisation");
                let name: String = comp.get("name");
                let ver: String = comp.get("version");
                let s3_key = forest_infrastructure::ports::object_store::keys::component_file(
                    &org, &name, &ver, &path,
                );

                if let Ok(content) = self.object_store.get(&s3_key).await {
                    files.push((path, content));
                }
            }
        }

        Ok(files)
    }

    pub async fn upload_binary(
        &self,
        upload_id: Uuid,
        os: &str,
        arch: &str,
        sha256: &str,
        binary_content: &[u8],
    ) -> anyhow::Result<u64> {
        let info = self.resolve_upload(upload_id).await?;
        let size_bytes = binary_content.len() as i64;

        let version: String =
            sqlx::query_scalar("SELECT version FROM component_staging WHERE id = $1")
                .bind(upload_id)
                .fetch_one(&self.db)
                .await
                .context("resolve version from staging")?;

        let s3_key = forest_infrastructure::ports::object_store::keys::component_binary(
            &info.organisation,
            &info.name,
            &version,
            os,
            arch,
        );
        self.object_store
            .put(&s3_key, binary_content)
            .await
            .context("store binary in S3")?;

        tracing::info!(
            key = %s3_key,
            size = size_bytes,
            "stored component binary in S3"
        );

        let db_result = sqlx::query(
            "INSERT INTO component_artifacts (component_id, version, os, arch, sha256, size_bytes, storage_path)
             VALUES ($1, $2, $3, $4, $5, $6, $7)
             ON CONFLICT (component_id, version, os, arch)
             DO UPDATE SET sha256 = $5, size_bytes = $6, storage_path = $7, created_at = now()",
        )
        .bind(upload_id)
        .bind(&version)
        .bind(os)
        .bind(arch)
        .bind(sha256)
        .bind(size_bytes)
        .bind(&s3_key)
        .execute(&self.db)
        .await
        .context("record artifact metadata");

        if let Err(e) = &db_result {
            tracing::warn!("DB write failed after S3 upload, cleaning up S3 object: {e:#}");
            let _ = self.object_store.delete(&s3_key).await;
        }

        db_result?;
        Ok(size_bytes as u64)
    }

    pub async fn publish_manifest(
        &self,
        upload_id: Uuid,
        manifest_json: &str,
    ) -> anyhow::Result<()> {
        let info = self.resolve_upload(upload_id).await?;

        const MAX_MANIFEST_SIZE: usize = 64 * 1024;
        if manifest_json.len() > MAX_MANIFEST_SIZE {
            anyhow::bail!(
                "manifest exceeds maximum size of {MAX_MANIFEST_SIZE} bytes (got {})",
                manifest_json.len()
            );
        }

        let parsed = forest_manifest::parse(manifest_json)
            .map_err(|e| anyhow::anyhow!("invalid manifest: {e:?}"))?;
        let shape = shape_to_str(parsed.shape).to_string();

        let key = component::stream_key(&info.organisation, &info.name);
        let mut root = self
            .event_store
            .load_or_default::<ComponentAggregate>(&key)
            .await?;

        ComponentAggregate::record_manifest(&mut root, upload_id)?;

        let manifest_json = manifest_json.to_string();
        let manifest_hash = forest_manifest::hash::manifest_hash(&manifest_json)
            .map_err(|e| anyhow::anyhow!("hashing manifest: {e:?}"))?;

        self.event_store
            .save_with(&mut root, move |tx| {
                Box::pin(async move {
                    sqlx::query(
                        "INSERT INTO component_manifests (component_id, version, manifest_json, manifest_hash)
                         SELECT $1, cs.version, $2::jsonb, $3
                         FROM component_staging cs WHERE cs.id = $1
                         ON CONFLICT (component_id, version)
                         DO UPDATE SET manifest_json = $2::jsonb, manifest_hash = $3, created_at = now()",
                    )
                    .bind(upload_id)
                    .bind(&manifest_json)
                    .bind(&manifest_hash)
                    .execute(&mut **tx)
                    .await
                    .context("publish manifest")?;

                    sqlx::query(
                        "UPDATE component_staging SET shape = $1 WHERE id = $2",
                    )
                    .bind(&shape)
                    .bind(upload_id)
                    .execute(&mut **tx)
                    .await
                    .context("update staging shape")?;

                    Ok(())
                })
            })
            .await?;

        Ok(())
    }

    async fn resolve_upload(&self, upload_id: Uuid) -> anyhow::Result<UploadInfo> {
        let row = sqlx::query(
            "SELECT organisation, name FROM component_staging
             WHERE id = $1 AND status = 'staged'",
        )
        .bind(upload_id)
        .fetch_optional(&self.db)
        .await
        .context("resolve upload")?
        .with_context(|| format!("upload {} not found or already committed", upload_id))?;

        Ok(UploadInfo {
            organisation: row.get("organisation"),
            name: row.get("name"),
        })
    }
}

pub trait ComponentServiceState {
    fn component_service(&self) -> ComponentService;
}

impl ComponentServiceState for crate::state::State {
    fn component_service(&self) -> ComponentService {
        ComponentService::new(
            self.event_store.clone(),
            self.db.clone(),
            self.object_store.clone(),
        )
    }
}
