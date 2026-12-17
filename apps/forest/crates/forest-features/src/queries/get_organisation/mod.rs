mod grpc;

use forest_persistence::repositories::organisation_directory::{
    OrganisationDirectory, OrganisationLookup, OrganisationRow,
};

#[derive(Clone)]
pub struct GetOrganisation {
    directory: OrganisationDirectory,
}

impl GetOrganisation {
    pub fn new(directory: OrganisationDirectory) -> Self {
        Self { directory }
    }

    pub async fn handle(
        &self,
        lookup: OrganisationLookup,
    ) -> anyhow::Result<Option<OrganisationRow>> {
        match lookup {
            OrganisationLookup::Id(id) => self.directory.get_by_id(id).await,
            OrganisationLookup::Name(name) => self.directory.get_by_name(&name).await,
        }
    }
}
