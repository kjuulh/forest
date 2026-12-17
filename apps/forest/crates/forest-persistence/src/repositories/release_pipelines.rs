use std::sync::Arc;

use anyhow::Context;
use async_trait::async_trait;
use forest_domain::release_pipelines::{PipelineStages, StageConfig, validate_pipeline};
use serde_json::Value;
use sqlx::{PgExecutor, PgPool};
use uuid::Uuid;

pub struct PipelineRecord {
    pub id: Uuid,
    pub project_id: Uuid,
    pub name: String,
    pub stages: Value,
    pub enabled: bool,
    pub created_at: chrono::DateTime<chrono::Utc>,
    pub updated_at: chrono::DateTime<chrono::Utc>,
}

pub struct CreatePipelineParams {
    pub project_id: Uuid,
    pub name: String,
    pub stages: PipelineStages,
}

pub struct UpdatePipelineParams {
    pub enabled: Option<bool>,
    pub stages: Option<PipelineStages>,
}

/// The one SQL copy. `reconcile_project_presets` runs these inside its own
/// transaction with a `&mut PgConnection`, so they take any `PgExecutor`; the
/// pool-backed repository below delegates here too.
pub async fn create<'e>(
    db: impl PgExecutor<'e>,
    project_id: Uuid,
    name: String,
    stages: Value,
) -> anyhow::Result<PipelineRecord> {
    sqlx::query_as!(
        PipelineRecord,
        r#"INSERT INTO release_pipelines (project_id, name, stages)
            VALUES ($1, $2, $3)
            RETURNING id, project_id, name, stages, enabled, created_at, updated_at"#,
        project_id,
        name,
        stages,
    )
    .fetch_one(db)
    .await
    .context("create release pipeline")
}

pub async fn update<'e>(
    db: impl PgExecutor<'e>,
    project_id: &Uuid,
    name: &str,
    enabled: Option<bool>,
    stages_json: Option<Value>,
) -> anyhow::Result<PipelineRecord> {
    let rec = sqlx::query_as!(
        PipelineRecord,
        r#"UPDATE release_pipelines SET
                enabled = COALESCE($3, enabled),
                stages = COALESCE($4, stages),
                updated_at = now()
            WHERE project_id = $1 AND name = $2
            RETURNING id, project_id, name, stages, enabled, created_at, updated_at"#,
        project_id,
        name,
        enabled,
        stages_json,
    )
    .fetch_optional(db)
    .await
    .context("update release pipeline")?
    .context("release pipeline not found")?;

    Ok(rec)
}

pub async fn delete<'e>(
    db: impl PgExecutor<'e>,
    project_id: &Uuid,
    name: &str,
) -> anyhow::Result<()> {
    let res = sqlx::query!(
        "DELETE FROM release_pipelines WHERE project_id = $1 AND name = $2",
        project_id,
        name,
    )
    .execute(db)
    .await
    .context("delete release pipeline")?;

    if res.rows_affected() != 1 {
        anyhow::bail!("release pipeline not found");
    }

    Ok(())
}

#[async_trait]
pub trait ReleasePipelineRepository: Send + Sync {
    async fn create(&self, params: CreatePipelineParams) -> anyhow::Result<PipelineRecord>;

    async fn update(
        &self,
        project_id: &Uuid,
        name: &str,
        params: UpdatePipelineParams,
    ) -> anyhow::Result<PipelineRecord>;

    async fn delete(&self, project_id: &Uuid, name: &str) -> anyhow::Result<()>;

    async fn list(&self, project_id: &Uuid) -> anyhow::Result<Vec<PipelineRecord>>;

    async fn get_by_name(
        &self,
        project_id: &Uuid,
        name: &str,
    ) -> anyhow::Result<Option<PipelineRecord>>;

    async fn get_enabled_for_project(
        &self,
        project_id: &Uuid,
    ) -> anyhow::Result<Option<PipelineRecord>>;
}

#[derive(Clone)]
pub struct ReleasePipelines(Arc<dyn ReleasePipelineRepository>);

impl ReleasePipelines {
    pub fn new(repository: impl ReleasePipelineRepository + 'static) -> Self {
        Self(Arc::new(repository))
    }

    pub async fn create(&self, params: CreatePipelineParams) -> anyhow::Result<PipelineRecord> {
        self.0.create(params).await
    }

    pub async fn update(
        &self,
        project_id: &Uuid,
        name: &str,
        params: UpdatePipelineParams,
    ) -> anyhow::Result<PipelineRecord> {
        self.0.update(project_id, name, params).await
    }

    pub async fn delete(&self, project_id: &Uuid, name: &str) -> anyhow::Result<()> {
        self.0.delete(project_id, name).await
    }

    pub async fn list(&self, project_id: &Uuid) -> anyhow::Result<Vec<PipelineRecord>> {
        self.0.list(project_id).await
    }

    pub async fn get_by_name(
        &self,
        project_id: &Uuid,
        name: &str,
    ) -> anyhow::Result<Option<PipelineRecord>> {
        self.0.get_by_name(project_id, name).await
    }

    pub async fn get_enabled_for_project(
        &self,
        project_id: &Uuid,
    ) -> anyhow::Result<Option<PipelineRecord>> {
        self.0.get_enabled_for_project(project_id).await
    }

    /// `use_pipeline` is a boolean, not a pipeline name. Prefer a pipeline
    /// for the matched environments and purpose, preserving the project's
    /// normal ordering among equally eligible pipelines.
    pub async fn for_release(
        &self,
        project_id: &Uuid,
        environments: &[String],
        proposed: bool,
    ) -> anyhow::Result<PipelineStages> {
        if environments.is_empty() && !proposed {
            let pipeline = self
                .get_enabled_for_project(project_id)
                .await?
                .context("no enabled release pipeline found for this project")?;
            return serde_json::from_value(pipeline.stages).context("parse pipeline stages");
        }
        let mut fallback = None;
        for pipeline in self
            .list(project_id)
            .await?
            .into_iter()
            .filter(|p| p.enabled)
        {
            let stages: PipelineStages =
                serde_json::from_value(pipeline.stages).context("parse pipeline stages")?;
            let covers = |target: &str| {
                stages.values().any(|stage| match &stage.config {
                    StageConfig::Plan {
                        environment,
                        destroy,
                        ..
                    } => environment == target && (!proposed || !destroy),
                    StageConfig::Deploy { environment } => !proposed && environment == target,
                    _ => false,
                })
            };
            if environments.is_empty() {
                if !stages
                    .values()
                    .any(|s| matches!(s.config, StageConfig::Plan { destroy: false, .. }))
                {
                    continue;
                }
            } else if !environments.iter().all(|env| covers(env)) {
                continue;
            }
            let deploys = stages.values().any(|s| matches!(&s.config,
                StageConfig::Deploy { environment } if environments.is_empty() || environments.contains(environment)
            ));
            if deploys != proposed {
                return Ok(stages);
            }
            fallback.get_or_insert(stages);
        }
        fallback.context("no enabled release pipeline targets the requested environments")
    }
}

pub struct PgReleasePipelines(PgPool);

impl PgReleasePipelines {
    pub fn new(db: PgPool) -> Self {
        Self(db)
    }
}

#[async_trait]
impl ReleasePipelineRepository for PgReleasePipelines {
    async fn create(&self, params: CreatePipelineParams) -> anyhow::Result<PipelineRecord> {
        validate_pipeline(&params.stages)?;
        let stages = serde_json::to_value(&params.stages)?;
        self::create(&self.0, params.project_id, params.name, stages).await
    }

    async fn update(
        &self,
        project_id: &Uuid,
        name: &str,
        params: UpdatePipelineParams,
    ) -> anyhow::Result<PipelineRecord> {
        let stages_json = if let Some(stages) = &params.stages {
            validate_pipeline(stages)?;
            Some(serde_json::to_value(stages)?)
        } else {
            None
        };

        self::update(&self.0, project_id, name, params.enabled, stages_json).await
    }

    async fn delete(&self, project_id: &Uuid, name: &str) -> anyhow::Result<()> {
        self::delete(&self.0, project_id, name).await
    }

    async fn list(&self, project_id: &Uuid) -> anyhow::Result<Vec<PipelineRecord>> {
        let recs = sqlx::query_as!(
            PipelineRecord,
            r#"SELECT id, project_id, name, stages, enabled, created_at, updated_at
            FROM release_pipelines
            WHERE project_id = $1
            ORDER BY name"#,
            project_id,
        )
        .fetch_all(&self.0)
        .await
        .context("list release pipelines")?;

        Ok(recs)
    }

    async fn get_by_name(
        &self,
        project_id: &Uuid,
        name: &str,
    ) -> anyhow::Result<Option<PipelineRecord>> {
        let rec = sqlx::query_as!(
            PipelineRecord,
            r#"SELECT id, project_id, name, stages, enabled, created_at, updated_at
            FROM release_pipelines
            WHERE project_id = $1 AND name = $2"#,
            project_id,
            name,
        )
        .fetch_optional(&self.0)
        .await
        .context("get release pipeline")?;

        Ok(rec)
    }

    async fn get_enabled_for_project(
        &self,
        project_id: &Uuid,
    ) -> anyhow::Result<Option<PipelineRecord>> {
        let rec = sqlx::query_as!(
            PipelineRecord,
            r#"SELECT id, project_id, name, stages, enabled, created_at, updated_at
            FROM release_pipelines
            WHERE project_id = $1 AND enabled = true
            ORDER BY name
            LIMIT 1"#,
            project_id,
        )
        .fetch_optional(&self.0)
        .await
        .context("get enabled pipeline")?;

        Ok(rec)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[sqlx::test(migrations = "../forest-server/migrations")]
    async fn a_trigger_requires_coverage_of_every_target_environment(
        db: PgPool,
    ) -> anyhow::Result<()> {
        let project = Uuid::now_v7();
        sqlx::query("INSERT INTO organisations(id,name) VALUES(gen_random_uuid(),'test')")
            .execute(&db)
            .await?;
        sqlx::query("INSERT INTO projects(id,organisation,project) VALUES($1,'test','cloud')")
            .bind(project)
            .execute(&db)
            .await?;
        let pipelines = ReleasePipelines::new(PgReleasePipelines::new(db));
        let environments = ["dev".to_owned(), "prod".to_owned()];
        let mut stages = serde_json::json!({"preview":{"type":"plan","environment":"dev"}});
        for name in ["partial", "whole"] {
            pipelines
                .create(CreatePipelineParams {
                    project_id: project,
                    name: name.into(),
                    stages: serde_json::from_value(stages.clone())?,
                })
                .await?;
            let result = pipelines.for_release(&project, &environments, true).await;
            if name == "partial" {
                assert!(result.is_err());
                stages["inspect"] = serde_json::json!({"type":"plan","environment":"prod"});
            } else {
                assert!(result?.contains_key("inspect"));
            }
        }
        Ok(())
    }
}
