mod grpc;

use forest_domain::projects::ProjectVisibility;
use forest_infrastructure::runtime::authorize::Authorizer;
use forest_persistence::repositories::organisation_directory::OrganisationDirectory;

#[derive(Clone)]
pub struct SetOrganisationVisibility {
    directory: OrganisationDirectory,
    auth: Authorizer,
}

impl SetOrganisationVisibility {
    pub fn new(directory: OrganisationDirectory, auth: Authorizer) -> Self {
        Self { directory, auth }
    }

    pub async fn handle(
        &self,
        organisation: &str,
        visibility: ProjectVisibility,
    ) -> Result<(), sqlx::Error> {
        self.directory
            .set_visibility(organisation, visibility.as_str())
            .await
    }
}
