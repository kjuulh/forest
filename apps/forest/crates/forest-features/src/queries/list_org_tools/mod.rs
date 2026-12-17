mod grpc;

pub use grpc::ListOrgToolsStream;

use forest_infrastructure::runtime::authorize::Authorizer;
use forest_persistence::repositories::registry::{OrgToolRow, RegistryReads};

#[derive(Clone)]
pub struct ListOrgTools {
    reads: RegistryReads,
    auth: Authorizer,
}

impl ListOrgTools {
    pub fn new(reads: RegistryReads, auth: Authorizer) -> Self {
        Self { reads, auth }
    }

    pub async fn handle(&self, organisation: &str) -> anyhow::Result<Vec<OrgToolRow>> {
        self.reads.list_org_tools(organisation).await
    }
}
