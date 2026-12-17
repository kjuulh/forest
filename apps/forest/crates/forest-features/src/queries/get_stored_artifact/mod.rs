use std::path::PathBuf;

use forest_infrastructure::ports::{artifact_objects::ArtifactObjects, object_store::keys};
use forest_persistence::repositories::artifacts::{ArtifactFileEntry, ArtifactPath, Artifacts};
use uuid::Uuid;

#[derive(Clone)]
pub struct StoredArtifactFiles {
    artifacts: Artifacts,
    objects: ArtifactObjects,
}

impl StoredArtifactFiles {
    pub fn new(artifacts: Artifacts, objects: ArtifactObjects) -> Self {
        Self { artifacts, objects }
    }

    pub async fn execution_files(
        &self,
        release: Uuid,
        artifact: Uuid,
        env: &str,
    ) -> anyhow::Result<Vec<(PathBuf, String)>> {
        Ok(self.execution_deployment(release, artifact, env).await?.0)
    }

    /// Interpret opaque source bytes only when the annotation declares their codec.
    pub async fn execution_deployment(
        &self,
        release: Uuid,
        artifact: Uuid,
        env: &str,
    ) -> anyhow::Result<(Vec<(PathBuf, String)>, bool)> {
        let use_native_codec = self
            .artifacts
            .execution_uses_native_codec(release, artifact)
            .await?;
        let files = self.get_files_for_release(&artifact, env).await?;
        Ok((files, use_native_codec))
    }

    pub async fn get_files_for_release(
        &self,
        id: &Uuid,
        env: &str,
    ) -> anyhow::Result<Vec<(PathBuf, String)>> {
        let staging_id = self.artifacts.staging_id(id).await?;
        let paths = self.artifacts.deployment_files(&staging_id, env).await?;
        Ok(self.read_paths(&staging_id, paths).await)
    }

    pub async fn get_spec_files(&self, id: &Uuid) -> anyhow::Result<Vec<(PathBuf, String)>> {
        let staging_id = self.artifacts.staging_id(id).await?;
        let paths = self.artifacts.spec_files(&staging_id).await?;
        Ok(self.read_paths(&staging_id, paths).await)
    }

    pub async fn get_artifact_files(
        &self,
        id: &Uuid,
        category: Option<&str>,
    ) -> anyhow::Result<Vec<ArtifactFileEntry>> {
        let staging_id = self.artifacts.staging_id(id).await?;
        let metadata = self.artifacts.files(&staging_id, category).await?;
        let mut entries = Vec::with_capacity(metadata.len());
        for file in metadata {
            let content = self
                .file_content(&staging_id, &file.env, &file.destination, &file.file_name)
                .await
                .unwrap_or_default();
            entries.push(ArtifactFileEntry {
                file_name: file.file_name,
                category: file.category,
                env: file.env,
                destination: file.destination,
                content,
            });
        }
        Ok(entries)
    }

    async fn read_paths(&self, id: &Uuid, paths: Vec<ArtifactPath>) -> Vec<(PathBuf, String)> {
        let mut files = Vec::new();
        for path in paths {
            if let Some(content) = self
                .file_content(id, &path.env, &path.destination, &path.file_name)
                .await
            {
                files.push((PathBuf::from(path.file_name), content));
            }
        }
        files
    }

    async fn file_content(
        &self,
        staging_id: &Uuid,
        env: &str,
        destination: &str,
        file_name: &str,
    ) -> Option<String> {
        let id = staging_id.to_string();
        let current = keys::artifact_file_by_name(&id, file_name);
        if let Ok(bytes) = self.objects.get(&current).await {
            return Some(String::from_utf8_lossy(&bytes).into_owned());
        }
        let legacy = keys::artifact_file(&id, env, destination, file_name);
        if let Ok(bytes) = self.objects.get(&legacy).await {
            return Some(String::from_utf8_lossy(&bytes).into_owned());
        }
        self.artifacts.blob_content(staging_id, file_name).await
    }
}
