mod postgres;
mod records;

pub use postgres::PgArtifacts;
pub use records::{
    ArtifactFileEntry, ArtifactFileMetadata, ArtifactPath, NewArtifactFile, StagedDeploymentFile,
};

use std::sync::Arc;

use async_trait::async_trait;
use uuid::Uuid;

#[async_trait]
pub trait ArtifactRepository: Send + Sync {
    async fn create_staging(
        &self,
        id: &Uuid,
        actor_id: Uuid,
        actor_type: &str,
    ) -> anyhow::Result<()>;

    async fn insert_blob(&self, content: &str) -> sqlx::Result<Uuid>;

    async fn insert_file(
        &self,
        id: &Uuid,
        file: &NewArtifactFile<'_>,
        blob_id: Uuid,
    ) -> sqlx::Result<()>;

    async fn staging_id(&self, id: &Uuid) -> anyhow::Result<Uuid>;

    async fn deployment_files(&self, id: &Uuid, env: &str) -> anyhow::Result<Vec<ArtifactPath>>;

    async fn spec_files(&self, id: &Uuid) -> anyhow::Result<Vec<ArtifactPath>>;

    async fn files(
        &self,
        id: &Uuid,
        category: Option<&str>,
    ) -> anyhow::Result<Vec<ArtifactFileMetadata>>;

    async fn commit(&self, id: &Uuid) -> anyhow::Result<Uuid>;

    async fn blob_content(&self, id: &Uuid, file_name: &str) -> Option<String>;

    async fn staged_deployment(&self, id: &Uuid) -> anyhow::Result<Vec<StagedDeploymentFile>>;

    async fn update_attribution(
        &self,
        id: &Uuid,
        file_name: &str,
        env: &str,
        destination: &str,
    ) -> anyhow::Result<()>;

    async fn execution_uses_native_codec(
        &self,
        release: Uuid,
        artifact: Uuid,
    ) -> anyhow::Result<bool>;
}

#[derive(Clone)]
pub struct Artifacts(Arc<dyn ArtifactRepository>);

impl Artifacts {
    pub fn new(repository: impl ArtifactRepository + 'static) -> Self {
        Self(Arc::new(repository))
    }

    pub async fn create_staging(
        &self,
        id: &Uuid,
        actor_id: Uuid,
        actor_type: &str,
    ) -> anyhow::Result<()> {
        self.0.create_staging(id, actor_id, actor_type).await
    }

    pub async fn insert_blob(&self, content: &str) -> sqlx::Result<Uuid> {
        self.0.insert_blob(content).await
    }

    pub async fn insert_file(
        &self,
        id: &Uuid,
        file: &NewArtifactFile<'_>,
        blob_id: Uuid,
    ) -> sqlx::Result<()> {
        self.0.insert_file(id, file, blob_id).await
    }

    pub async fn staging_id(&self, id: &Uuid) -> anyhow::Result<Uuid> {
        self.0.staging_id(id).await
    }

    pub async fn deployment_files(
        &self,
        id: &Uuid,
        env: &str,
    ) -> anyhow::Result<Vec<ArtifactPath>> {
        self.0.deployment_files(id, env).await
    }

    pub async fn spec_files(&self, id: &Uuid) -> anyhow::Result<Vec<ArtifactPath>> {
        self.0.spec_files(id).await
    }

    pub async fn files(
        &self,
        id: &Uuid,
        category: Option<&str>,
    ) -> anyhow::Result<Vec<ArtifactFileMetadata>> {
        self.0.files(id, category).await
    }

    pub async fn commit(&self, id: &Uuid) -> anyhow::Result<Uuid> {
        self.0.commit(id).await
    }

    pub async fn blob_content(&self, id: &Uuid, file_name: &str) -> Option<String> {
        self.0.blob_content(id, file_name).await
    }

    pub async fn staged_deployment(&self, id: &Uuid) -> anyhow::Result<Vec<StagedDeploymentFile>> {
        self.0.staged_deployment(id).await
    }

    pub async fn update_attribution(
        &self,
        id: &Uuid,
        file_name: &str,
        env: &str,
        destination: &str,
    ) -> anyhow::Result<()> {
        self.0
            .update_attribution(id, file_name, env, destination)
            .await
    }

    pub async fn execution_uses_native_codec(
        &self,
        release: Uuid,
        artifact: Uuid,
    ) -> anyhow::Result<bool> {
        self.0.execution_uses_native_codec(release, artifact).await
    }
}
