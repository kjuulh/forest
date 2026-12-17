use forest_domain::identity::Actor;
use forest_grpc_mapping::registry as wire;
use forest_infrastructure::runtime::authorize::{AuthorizationResult, Authorizer};
use forest_persistence::repositories::registry_writes::RegistryWrites;
use uuid::Uuid;

pub(super) trait RequireUpload {
    async fn require_upload(
        &self,
        registry: &RegistryWrites,
        actor: &Actor,
        upload_id: Uuid,
    ) -> AuthorizationResult;
}

impl RequireUpload for Authorizer {
    async fn require_upload(
        &self,
        registry: &RegistryWrites,
        actor: &Actor,
        upload_id: Uuid,
    ) -> AuthorizationResult {
        let organisation =
            wire::staged_organisation(registry.upload_organisation(upload_id).await)?;
        self.require_component_publish(actor, &organisation).await
    }
}
