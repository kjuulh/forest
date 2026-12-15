//! The `triggers` rows the API reads. A missing row never proves a trigger is gone, so `get`
//! answers `Option`.

mod error;
mod records;

pub use error::TriggersError;
pub use records::TriggerRecord;

use std::sync::Arc;

use anyhow::Context;
use async_trait::async_trait;
use sqlx::PgPool;
use uuid::Uuid;

use forest_domain::triggers::{
    AnnotationMatchData, TriggerMatch, TriggerPatterns, matches_trigger,
};

#[async_trait]
pub trait TriggersReadModel: Send + Sync {
    async fn list(&self, project_id: &Uuid) -> anyhow::Result<Vec<TriggerRecord>>;

    async fn get_by_name(
        &self,
        project_id: &Uuid,
        name: &str,
    ) -> anyhow::Result<Option<TriggerRecord>>;

    /// The enabled triggers whose patterns match the annotation, in name order.
    async fn evaluate(
        &self,
        project_id: &Uuid,
        data: &AnnotationMatchData,
    ) -> anyhow::Result<Vec<TriggerMatch>>;
}

#[derive(Clone)]
pub struct Triggers(Arc<dyn TriggersReadModel>);

impl Triggers {
    pub fn new(read_model: impl TriggersReadModel + 'static) -> Self {
        Self(Arc::new(read_model))
    }

    pub async fn list(&self, project_id: &Uuid) -> anyhow::Result<Vec<TriggerRecord>> {
        self.0.list(project_id).await
    }

    pub async fn get_by_name(
        &self,
        project_id: &Uuid,
        name: &str,
    ) -> anyhow::Result<Option<TriggerRecord>> {
        self.0.get_by_name(project_id, name).await
    }

    pub async fn evaluate(
        &self,
        project_id: &Uuid,
        data: &AnnotationMatchData,
    ) -> anyhow::Result<Vec<TriggerMatch>> {
        self.0.evaluate(project_id, data).await
    }
}

pub struct PgTriggers(PgPool);

impl PgTriggers {
    pub fn new(pool: PgPool) -> Self {
        Self(pool)
    }
}

#[async_trait]
impl TriggersReadModel for PgTriggers {
    async fn list(&self, project_id: &Uuid) -> anyhow::Result<Vec<TriggerRecord>> {
        let recs = sqlx::query_as!(
            TriggerRecord,
            r#"SELECT
                id, project_id, name, enabled,
                branch_pattern, title_pattern, author_pattern,
                commit_message_pattern, source_type_pattern,
                target_environments, target_destinations,
                force_release, use_pipeline, created_at, updated_at
            FROM triggers
            WHERE project_id = $1
            ORDER BY name"#,
            project_id,
        )
        .fetch_all(&self.0)
        .await
        .context("list triggers")?;

        Ok(recs)
    }

    async fn get_by_name(
        &self,
        project_id: &Uuid,
        name: &str,
    ) -> anyhow::Result<Option<TriggerRecord>> {
        let rec = sqlx::query_as!(
            TriggerRecord,
            r#"SELECT
                id, project_id, name, enabled,
                branch_pattern, title_pattern, author_pattern,
                commit_message_pattern, source_type_pattern,
                target_environments, target_destinations,
                force_release, use_pipeline, created_at, updated_at
            FROM triggers
            WHERE project_id = $1 AND name = $2"#,
            project_id,
            name,
        )
        .fetch_optional(&self.0)
        .await
        .context("get trigger by name")?;

        Ok(rec)
    }

    async fn evaluate(
        &self,
        project_id: &Uuid,
        data: &AnnotationMatchData,
    ) -> anyhow::Result<Vec<TriggerMatch>> {
        let triggers = sqlx::query_as!(
            TriggerRecord,
            r#"SELECT
                id, project_id, name, enabled,
                branch_pattern, title_pattern, author_pattern,
                commit_message_pattern, source_type_pattern,
                target_environments, target_destinations,
                force_release, use_pipeline, created_at, updated_at
            FROM triggers
            WHERE project_id = $1 AND enabled = true
            ORDER BY name"#,
            project_id,
        )
        .fetch_all(&self.0)
        .await
        .context("evaluate triggers")?;

        let mut matches = Vec::new();
        for t in triggers {
            let patterns = TriggerPatterns {
                branch: t.branch_pattern,
                title: t.title_pattern,
                author: t.author_pattern,
                commit_message: t.commit_message_pattern,
                source_type: t.source_type_pattern,
            };
            let (matched, invalid) = matches_trigger(&patterns, data);
            for pattern in invalid {
                tracing::warn!(
                    pattern = %pattern.pattern,
                    "invalid regex in trigger: {}",
                    pattern.error
                );
            }
            if matched {
                matches.push(TriggerMatch {
                    trigger_name: t.name,
                    target_environments: t.target_environments,
                    target_destinations: t.target_destinations,
                    force_release: t.force_release,
                    use_pipeline: t.use_pipeline,
                });
            }
        }

        Ok(matches)
    }
}
