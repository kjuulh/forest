mod grpc;

use forest_infrastructure::runtime::authorize::Authorizer;
use forest_persistence::repositories::registry::{ComponentVersion, RegistryReads};

#[derive(Clone)]
pub struct GetComponent {
    reads: RegistryReads,
    auth: Authorizer,
}

impl GetComponent {
    pub fn new(reads: RegistryReads, auth: Authorizer) -> Self {
        Self { reads, auth }
    }

    pub async fn handle(
        &self,
        name: &str,
        organisation: &str,
    ) -> anyhow::Result<Option<ComponentVersion>> {
        self.reads.get_component(name, organisation).await
    }
}
