mod grpc;

use forest_infrastructure::runtime::authorize::Authorizer;
use forest_persistence::repositories::registry::{ComponentVersion, RegistryReads};

#[derive(Clone)]
pub struct GetComponentVersion {
    reads: RegistryReads,
    auth: Authorizer,
}

impl GetComponentVersion {
    pub fn new(reads: RegistryReads, auth: Authorizer) -> Self {
        Self { reads, auth }
    }

    pub async fn handle(
        &self,
        name: &str,
        organisation: &str,
        version: &str,
    ) -> anyhow::Result<Option<ComponentVersion>> {
        self.reads
            .get_component_version(name, organisation, version)
            .await
    }
}
