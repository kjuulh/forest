mod postgres;

pub use postgres::PgRegistryWrites;
pub(crate) use postgres::has_artifacts;

use std::sync::Arc;

use anyhow::Result;
use async_trait::async_trait;
use uuid::Uuid;

pub struct UploadInfo {
    pub organisation: String,
    pub name: String,
}

pub struct CueComponent {
    pub organisation: String,
    pub name: String,
    pub version: String,
}

pub struct BinaryMetadata<'a> {
    pub upload_id: Uuid,
    pub version: &'a str,
    pub os: &'a str,
    pub arch: &'a str,
    pub sha256: &'a str,
    pub storage_path: &'a str,
    pub size_bytes: i64,
}

#[async_trait]
pub trait RegistryWriteModel: Send + Sync {
    async fn upload_organisation(&self, upload_id: Uuid) -> Result<Option<String>, sqlx::Error>;

    async fn resolve_upload(&self, upload_id: Uuid) -> Result<UploadInfo>;

    async fn staging_version(&self, upload_id: Uuid) -> Result<String>;

    async fn has_artifacts(&self, upload_id: Uuid) -> bool;

    async fn cue_paths(&self, upload_id: Uuid) -> Result<Vec<String>>;

    async fn cue_component(&self, upload_id: Uuid) -> Result<Option<CueComponent>>;

    async fn record_binary(&self, metadata: BinaryMetadata<'_>) -> Result<()>;
}

#[derive(Clone)]
pub struct RegistryWrites(Arc<dyn RegistryWriteModel>);

impl RegistryWrites {
    pub fn new(write_model: impl RegistryWriteModel + 'static) -> Self {
        Self(Arc::new(write_model))
    }

    pub async fn upload_organisation(
        &self,
        upload_id: Uuid,
    ) -> Result<Option<String>, sqlx::Error> {
        self.0.upload_organisation(upload_id).await
    }

    pub async fn resolve_upload(&self, upload_id: Uuid) -> Result<UploadInfo> {
        self.0.resolve_upload(upload_id).await
    }

    pub async fn staging_version(&self, upload_id: Uuid) -> Result<String> {
        self.0.staging_version(upload_id).await
    }

    pub async fn has_artifacts(&self, upload_id: Uuid) -> bool {
        self.0.has_artifacts(upload_id).await
    }

    pub async fn cue_paths(&self, upload_id: Uuid) -> Result<Vec<String>> {
        self.0.cue_paths(upload_id).await
    }

    pub async fn cue_component(&self, upload_id: Uuid) -> Result<Option<CueComponent>> {
        self.0.cue_component(upload_id).await
    }

    pub async fn record_binary(&self, metadata: BinaryMetadata<'_>) -> Result<()> {
        self.0.record_binary(metadata).await
    }
}
