use anyhow::Context;
use forest_domain::release_pipelines::{PipelineStages, StageConfig, validate_pipeline};
use forest_persistence::repositories::release_pipelines::{self, PipelineRecord};
use sqlx::PgPool;
use uuid::Uuid;

use crate::State;

pub struct CreatePipelineParams {
    pub project_id: Uuid,
    pub name: String,
    pub stages: PipelineStages,
}

pub struct UpdatePipelineParams {
    pub enabled: Option<bool>,
    pub stages: Option<PipelineStages>,
}

#[derive(Clone)]
pub struct ReleasePipelineRegistry {
    db: PgPool,
}

impl ReleasePipelineRegistry {
    pub async fn create(&self, params: CreatePipelineParams) -> anyhow::Result<PipelineRecord> {
        validate_pipeline(&params.stages)?;
        let stages = serde_json::to_value(&params.stages)?;
        release_pipelines::create(&self.db, params.project_id, params.name, stages).await
    }

    pub async fn update(
        &self,
        project_id: &Uuid,
        name: &str,
        params: UpdatePipelineParams,
    ) -> anyhow::Result<PipelineRecord> {
        let stages_json = if let Some(ref stages) = params.stages {
            validate_pipeline(stages)?;
            Some(serde_json::to_value(stages)?)
        } else {
            None
        };

        release_pipelines::update(&self.db, project_id, name, params.enabled, stages_json).await
    }

    pub async fn delete(&self, project_id: &Uuid, name: &str) -> anyhow::Result<()> {
        release_pipelines::delete(&self.db, project_id, name).await
    }

    pub async fn list(&self, project_id: &Uuid) -> anyhow::Result<Vec<PipelineRecord>> {
        let recs = sqlx::query_as!(
            PipelineRecord,
            r#"SELECT id, project_id, name, stages, enabled, created_at, updated_at
            FROM release_pipelines
            WHERE project_id = $1
            ORDER BY name"#,
            project_id,
        )
        .fetch_all(&self.db)
        .await
        .context("list release pipelines")?;

        Ok(recs)
    }

    pub async fn get_by_name(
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
        .fetch_optional(&self.db)
        .await
        .context("get release pipeline")?;

        Ok(rec)
    }

    pub async fn get_enabled_for_project(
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
        .fetch_optional(&self.db)
        .await
        .context("get enabled pipeline")?;

        Ok(rec)
    }

    /// `use_pipeline` is a boolean, not a pipeline name. Prefer a pipeline
    /// for the matched environments and purpose, preserving the project's
    /// normal ordering among equally eligible pipelines.
    pub(crate) async fn for_release(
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

#[cfg(test)]
mod tests {
    use super::*;

    #[sqlx::test(migrations = "./migrations")]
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
        let registry = ReleasePipelineRegistry { db };
        let environments = ["dev".to_owned(), "prod".to_owned()];
        let mut stages = serde_json::json!({"preview":{"type":"plan","environment":"dev"}});
        for name in ["partial", "whole"] {
            registry
                .create(CreatePipelineParams {
                    project_id: project,
                    name: name.into(),
                    stages: serde_json::from_value(stages.clone())?,
                })
                .await?;
            let result = registry.for_release(&project, &environments, true).await;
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

pub trait ReleasePipelineRegistryState {
    fn release_pipeline_registry(&self) -> ReleasePipelineRegistry;
}

impl ReleasePipelineRegistryState for State {
    fn release_pipeline_registry(&self) -> ReleasePipelineRegistry {
        ReleasePipelineRegistry {
            db: self.db.clone(),
        }
    }
}
