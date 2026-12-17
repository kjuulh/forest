mod grpc;

use forest_infrastructure::runtime::authorize::Authorizer;
use uuid::Uuid;

use super::get_stored_artifact::StoredArtifactFiles;

#[derive(Clone)]
pub struct GetArtifactSpec {
    files: StoredArtifactFiles,
    auth: Authorizer,
}

impl GetArtifactSpec {
    pub fn new(files: StoredArtifactFiles, auth: Authorizer) -> Self {
        Self { files, auth }
    }

    pub async fn handle(&self, id: &Uuid) -> anyhow::Result<String> {
        let spec_files = self.files.get_spec_files(id).await?;
        let selected = spec_files
            .iter()
            .position(|(path, _)| path.file_name().is_some_and(|n| n == "forest.cue"))
            .unwrap_or(0);
        Ok(spec_files
            .into_iter()
            .nth(selected)
            .map(|(_, content)| content)
            .unwrap_or_default())
    }
}
