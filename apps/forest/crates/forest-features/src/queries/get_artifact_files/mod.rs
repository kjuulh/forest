mod grpc;

use forest_infrastructure::runtime::authorize::Authorizer;
use forest_persistence::repositories::artifacts::ArtifactFileEntry;
use uuid::Uuid;

use super::get_stored_artifact::StoredArtifactFiles;

#[derive(Clone)]
pub struct GetArtifactFiles {
    files: StoredArtifactFiles,
    auth: Authorizer,
}

impl GetArtifactFiles {
    pub fn new(files: StoredArtifactFiles, auth: Authorizer) -> Self {
        Self { files, auth }
    }

    pub async fn handle(
        &self,
        id: &Uuid,
        category: Option<&str>,
    ) -> anyhow::Result<Vec<ArtifactFileEntry>> {
        self.files.get_artifact_files(id, category).await
    }
}
