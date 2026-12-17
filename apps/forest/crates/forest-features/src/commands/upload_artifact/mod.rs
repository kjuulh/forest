mod grpc;

use anyhow::Context;
use forest_domain::artifacts::StagingArtifactID;
use forest_infrastructure::ports::{artifact_objects::ArtifactObjects, object_store::keys};
use forest_persistence::repositories::artifacts::{Artifacts, NewArtifactFile};

#[derive(Clone)]
pub struct UploadArtifact {
    artifacts: Artifacts,
    objects: ArtifactObjects,
}

impl UploadArtifact {
    pub fn new(artifacts: Artifacts, objects: ArtifactObjects) -> Self {
        Self { artifacts, objects }
    }

    pub async fn handle(
        &self,
        id: &StagingArtifactID,
        file: NewArtifactFile<'_>,
    ) -> anyhow::Result<()> {
        let key = keys::artifact_file_by_name(&id.id().to_string(), file.name);
        self.objects
            .put(&key, file.content.as_bytes())
            .await
            .context("store artifact file in S3")?;

        let blob_id = match self.artifacts.insert_blob(file.content).await {
            Ok(id) => id,
            Err(e) => {
                self.cleanup(&key, &e).await;
                return Err(e.into());
            }
        };
        if let Err(e) = self.artifacts.insert_file(id.id(), &file, blob_id).await {
            self.cleanup(&key, &e).await;
            return Err(e).context("create artifact file");
        }
        Ok(())
    }

    async fn cleanup(&self, key: &str, error: &(dyn std::fmt::Display + Sync)) {
        tracing::warn!(target: "forest_server::services::artifact_staging_registry", "DB write failed after S3 upload, cleaning up: {error:#}");
        let _ = self.objects.delete(key).await;
    }
}
