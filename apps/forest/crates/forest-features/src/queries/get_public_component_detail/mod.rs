mod grpc;

use forest_infrastructure::runtime::authorize::Authorizer;

use super::get_component_detail::{ComponentDetail, ComponentDetails};

#[derive(Clone)]
pub struct GetPublicComponentDetail {
    details: ComponentDetails,
    auth: Authorizer,
}

impl GetPublicComponentDetail {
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
