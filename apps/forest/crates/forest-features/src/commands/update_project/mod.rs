mod grpc;

use forest_domain::projects::{ProjectFieldTooLong, ProjectFieldUpdate, ProjectRecord};
use forest_infrastructure::runtime::authorize::Authorizer;
use forest_persistence::repositories::projects;
use forest_pipeline::CommandPipeline;

use super::reconcile_project_presets::ReconcileProjectPresets;

#[derive(Clone)]
pub struct UpdateProject {
    pipeline: CommandPipeline,
    presets: ReconcileProjectPresets,
    auth: Authorizer,
}

#[derive(Debug, thiserror::Error)]
pub enum UpdateProjectError {
    #[error(transparent)]
    InvalidFields(#[from] ProjectFieldTooLong),
    #[error("project not found")]
    NotFound,
    #[error("update project fields")]
    Fields(#[source] anyhow::Error),
    #[error("reconcile org rule sets for project")]
    Presets(#[source] anyhow::Error),
}

impl UpdateProject {
    pub fn new(
        pipeline: CommandPipeline,
        presets: ReconcileProjectPresets,
        auth: Authorizer,
    ) -> Self {
        Self {
            pipeline,
            presets,
            auth,
        }
    }

    pub async fn handle(
        &self,
        organisation: &str,
        project: &str,
        update: ProjectFieldUpdate<'_>,
    ) -> Result<ProjectRecord, UpdateProjectError> {
        update.validate()?;
        let mut batch = self
            .pipeline
            .batch()
            .await
            .map_err(|error| UpdateProjectError::Fields(error.into()))?;
        let row = projects::update_fields_in(batch.connection(), organisation, project, update)
            .await
            .map_err(UpdateProjectError::Fields)?
            .ok_or(UpdateProjectError::NotFound)?;

        self.presets
            .apply_in(&mut batch, organisation, &row.preset)
            .await
            .map_err(UpdateProjectError::Presets)?;
        let record = row.into_record().map_err(UpdateProjectError::Fields)?;
        batch
            .commit()
            .await
            .map_err(|error| UpdateProjectError::Presets(error.into()))?;
        Ok(record)
    }
}
