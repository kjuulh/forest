mod grpc;

use anyhow::Context;
use forest_infrastructure::ports::object_store::{ObjectStore, keys};
use forest_infrastructure::runtime::authorize::Authorizer;
use forest_persistence::repositories::registry_writes::{BinaryMetadata, RegistryWrites};
use uuid::Uuid;

#[derive(Clone)]
pub struct UploadComponentBinary {
    registry: RegistryWrites,
    objects: ObjectStore,
    auth: Authorizer,
}

impl UploadComponentBinary {
    pub fn new(registry: RegistryWrites, objects: ObjectStore, auth: Authorizer) -> Self {
        Self {
            registry,
            objects,
            auth,
        }
    }

    pub async fn handle(
        &self,
        upload_id: Uuid,
        os: &str,
        arch: &str,
        sha256: &str,
        binary_content: &[u8],
    ) -> anyhow::Result<u64> {
        let info = self.registry.resolve_upload(upload_id).await?;
        let size_bytes = binary_content.len() as i64;
        let version = self.registry.staging_version(upload_id).await?;
        let s3_key = keys::component_binary(&info.organisation, &info.name, &version, os, arch);
        self.objects
            .put(&s3_key, binary_content)
            .await
            .context("store binary in S3")?;
        tracing::info!(target: "forest_server::services::component_aggregate", key = %s3_key, size = size_bytes, "stored component binary in S3");

        let db_result = self
            .registry
            .record_binary(BinaryMetadata {
                upload_id,
                version: &version,
                os,
                arch,
                sha256,
                size_bytes,
                storage_path: &s3_key,
            })
            .await;
        super::finish_component_object(db_result, &self.objects, &s3_key).await?;
        Ok(size_bytes as u64)
    }
}
