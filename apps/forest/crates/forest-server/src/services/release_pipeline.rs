use anyhow::Context;
use forest_domain::release_pipelines::{PipelineStages, validate_pipeline};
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

    /// Pull request previews need the enabled pipeline that only plans; the
    /// ordinary release pipeline for the same project may deploy.
    pub async fn get_enabled_plan_only_for_project(
        &self,
        project_id: &Uuid,
    ) -> anyhow::Result<Option<PipelineRecord>> {
        Ok(self
            .list(project_id)
            .await?
            .into_iter()
            .filter(|pipeline| pipeline.enabled)
            .find(|pipeline| {
                serde_json::from_value::<PipelineStages>(pipeline.stages.clone())
                    .is_ok_and(|stages| {
                        forest_domain::pr_preview::validate_plan_only_pipeline(&stages).is_ok()
                    })
            }))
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
