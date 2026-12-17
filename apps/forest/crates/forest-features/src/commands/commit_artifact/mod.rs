mod grpc;

use anyhow::Context;
use forest_domain::artifacts::{StagingArtifactID, attribute_files, parse_items};
use forest_persistence::repositories::artifacts::Artifacts;
use std::{collections::HashMap, path::PathBuf};
use uuid::Uuid;

#[derive(Clone)]
pub struct CommitArtifact {
    artifacts: Artifacts,
}

impl CommitArtifact {
    pub fn new(artifacts: Artifacts) -> Self {
        Self { artifacts }
    }

    pub async fn handle(&self, id: &StagingArtifactID) -> anyhow::Result<Uuid> {
        self.reattribute_deployment_files(id.id())
            .await
            .context("attribute this artifact's deployment files")?;
        self.artifacts.commit(id.id()).await
    }

    async fn reattribute_deployment_files(&self, id: &Uuid) -> anyhow::Result<()> {
        let rows = self.artifacts.staged_deployment(id).await?;
        if rows.is_empty() {
            return Ok(());
        }
        let files: Vec<_> = rows
            .iter()
            .map(|r| {
                (
                    PathBuf::from(&r.file_name),
                    r.content.clone().unwrap_or_default(),
                )
            })
            .collect();
        let items = parse_items(&files)?;
        if items.is_empty() {
            return Ok(());
        }
        let current: HashMap<_, _> = rows
            .iter()
            .map(|r| {
                (
                    r.file_name.as_str(),
                    (r.env.as_str(), r.destination.as_str()),
                )
            })
            .collect();
        for (file_name, env, destination) in attribute_files(&files, &items) {
            if current.get(file_name) == Some(&(env.as_str(), destination.as_str())) {
                continue;
            }
            self.artifacts
                .update_attribution(id, file_name, &env, &destination)
                .await?;
            tracing::debug!(target: "forest_server::services::artifact_staging_registry", file_name, env, destination, "corrected a deployment file's attribution from its item record");
        }
        Ok(())
    }
}
