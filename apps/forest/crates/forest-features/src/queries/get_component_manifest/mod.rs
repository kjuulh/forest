mod grpc;

use forest_infrastructure::runtime::authorize::Authorizer;
use forest_persistence::repositories::registry::RegistryReads;

#[derive(Clone)]
pub struct GetComponentManifest {
    reads: RegistryReads,
    auth: Authorizer,
}

impl GetComponentManifest {
    pub fn new(reads: RegistryReads, auth: Authorizer) -> Self {
        Self { reads, auth }
    }

    pub async fn handle(
        &self,
        organisation: &str,
        name: &str,
        version: &str,
    ) -> anyhow::Result<Option<String>> {
        self.reads.get_manifest(organisation, name, version).await
    }
}
