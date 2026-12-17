mod grpc;

use forest_infrastructure::{ports::object_store::ObjectStore, runtime::authorize::Authorizer};
use forest_persistence::repositories::registry::{
    ComponentVersionInfo, DetailMetadata, RegistryReads,
};

#[derive(Clone)]
pub struct GetComponentDetail {
    details: ComponentDetails,
    auth: Authorizer,
}

impl GetComponentDetail {
    pub fn new(details: ComponentDetails, auth: Authorizer) -> Self {
        Self { details, auth }
    }

    pub async fn handle(
        &self,
        organisation: &str,
        name: &str,
    ) -> anyhow::Result<Option<ComponentDetail>> {
        self.details.get(organisation, name).await
    }
}

pub struct ComponentDetail {
    pub latest_version: String,
    pub metadata: DetailMetadata,
    pub versions: Vec<ComponentVersionInfo>,
    pub manifest_json: String,
    pub readme: String,
}

#[derive(Clone)]
pub struct ComponentDetails {
    reads: RegistryReads,
    objects: ObjectStore,
}

impl ComponentDetails {
    pub fn new(reads: RegistryReads, objects: ObjectStore) -> Self {
        Self { reads, objects }
    }

    pub(super) async fn get(
        &self,
        organisation: &str,
        name: &str,
    ) -> anyhow::Result<Option<ComponentDetail>> {
        let Some(latest) = self.reads.get_component(name, organisation).await? else {
            return Ok(None);
        };
        let version = latest.version;
        let versions = self.reads.list_versions(organisation, name).await?;
        let manifest = self
            .reads
            .get_manifest(organisation, name, &version)
            .await?;
        let metadata = self
            .reads
            .detail_metadata(organisation, name, &version)
            .await;
        let readme = self
            .load_readme(organisation, name, &version)
            .await
            .unwrap_or_default();

        Ok(Some(ComponentDetail {
            latest_version: version,
            metadata,
            versions,
            manifest_json: manifest.unwrap_or_default(),
            readme,
        }))
    }

    async fn load_readme(
        &self,
        organisation: &str,
        name: &str,
        version: &str,
    ) -> anyhow::Result<String> {
        let Some(file_path) = self.reads.readme_path(organisation, name, version).await? else {
            return Ok(String::new());
        };
        let s3_key = forest_infrastructure::ports::object_store::keys::component_file(
            organisation,
            name,
            version,
            &file_path,
        );
        const READ_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(5);
        const MAX_README_BYTES: usize = 1024 * 1024;
        let fetch = self.objects.get(&s3_key);
        let bytes = match tokio::time::timeout(READ_TIMEOUT, fetch).await {
            Ok(Ok(b)) => b,
            Ok(Err(e)) => {
                tracing::warn!(target: "forest_server::services::component_aggregate","README S3 fetch failed for {organisation}/{name}@{version}: {e:#}");
                return Ok(String::new());
            }
            Err(_) => {
                tracing::warn!(target: "forest_server::services::component_aggregate",
                    "README S3 fetch timed out (>{READ_TIMEOUT:?}) for {organisation}/{name}@{version}"
                );
                return Ok(String::new());
            }
        };

        let truncated: &[u8] = if bytes.len() > MAX_README_BYTES {
            tracing::warn!(target: "forest_server::services::component_aggregate",
                "README at {organisation}/{name}@{version} exceeds {MAX_README_BYTES} bytes ({} actual); truncating",
                bytes.len()
            );
            &bytes[..MAX_README_BYTES]
        } else {
            &bytes
        };

        Ok(String::from_utf8_lossy(truncated).into_owned())
    }
}
