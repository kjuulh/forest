use connectrpc::{RequestContext, Response, ServiceRequest, ServiceResult};
use forest_grpc_mapping::projection_settings::{to_connect_error, to_proto};
use forest_persistence::repositories::projection_settings::ChangeError;
use forest_release_intents_proto::forest::v1 as wire;

use super::GetProjectionSettings;

impl GetProjectionSettings {
    pub async fn connect(
        &self,
        ctx: RequestContext,
        _request: ServiceRequest<'_, wire::GetProjectionSettingsRequest>,
    ) -> ServiceResult<wire::GetProjectionSettingsResponse> {
        let actor = self.auth.actor(&ctx)?;
        self.auth.require_platform(&ctx, actor)?;
        let snapshot = self
            .handle()
            .await
            .map_err(|error| to_connect_error(ChangeError::Store(error)))?;
        Response::ok(wire::GetProjectionSettingsResponse {
            settings: Some(to_proto(snapshot, self.overrides)).into(),
            ..Default::default()
        })
    }
}
