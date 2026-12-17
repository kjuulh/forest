mod grpc;

use forest_persistence::repositories::organisation_directory::{
    OrganisationDirectory, OrganisationRow, Page,
};

#[derive(Clone)]
pub struct SearchOrganisations {
    directory: OrganisationDirectory,
}

impl SearchOrganisations {
    pub fn new(directory: OrganisationDirectory) -> Self {
        Self { directory }
    }

    pub async fn handle(
        &self,
        query: &str,
        limit: i64,
        offset: i64,
    ) -> anyhow::Result<Page<OrganisationRow>> {
        self.directory.search(query, limit, offset).await
    }
}
