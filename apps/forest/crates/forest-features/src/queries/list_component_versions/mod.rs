mod grpc;

use forest_infrastructure::runtime::authorize::Authorizer;
use forest_persistence::repositories::registry::{ComponentVersionInfo, RegistryReads};

#[derive(Clone)]
pub struct ListComponentVersions {
    reads: RegistryReads,
    auth: Authorizer,
}

impl ListComponentVersions {
    pub fn new(reads: RegistryReads, auth: Authorizer) -> Self {
        Self { reads, auth }
    }

    pub async fn handle(
        &self,
        organisation: &str,
        name: &str,
    ) -> anyhow::Result<Vec<ComponentVersionInfo>> {
        self.reads.list_versions(organisation, name).await
    }
}
