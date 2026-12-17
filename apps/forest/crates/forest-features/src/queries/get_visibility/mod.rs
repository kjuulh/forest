mod grpc;

use forest_infrastructure::runtime::authorize::Authorizer;
use forest_persistence::repositories::organisation_directory::{
    OrganisationDirectory, VisibilityReadError, VisibilityRecord,
};

#[derive(Clone)]
pub struct GetVisibility {
    directory: OrganisationDirectory,
    auth: Authorizer,
}

impl GetVisibility {
    pub fn new(directory: OrganisationDirectory, auth: Authorizer) -> Self {
        Self { directory, auth }
    }

    pub async fn handle(
        &self,
        organisation: &str,
        project: Option<&str>,
    ) -> Result<VisibilityRecord, VisibilityReadError> {
        self.directory.get_visibility(organisation, project).await
    }
}
