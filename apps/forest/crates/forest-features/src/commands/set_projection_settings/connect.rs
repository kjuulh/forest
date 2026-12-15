use connectrpc::{RequestContext, Response, ServiceRequest, ServiceResult};
use forest_grpc_mapping::projection_settings::{from_proto, to_connect_error, to_proto};
use forest_persistence::repositories::projection_settings::ChangeError;
use forest_release_intents_proto::forest::v1 as wire;

use super::SetProjectionSettings;

impl SetProjectionSettings {
    pub async fn connect(
        &self,
        ctx: RequestContext,
        request: ServiceRequest<'_, wire::SetProjectionSettingsRequest>,
    ) -> ServiceResult<wire::SetProjectionSettingsResponse> {
        let actor = self.auth.actor(&ctx)?;
        self.auth.require_platform(&ctx, actor)?;
        let expected_revision = request
            .expected_revision
            .filter(|revision| *revision >= 0)
            .ok_or_else(|| {
                to_connect_error(ChangeError::Invalid(
                    "expected_revision must be provided and nonnegative",
                ))
            })?;
        let desired = request.desired.as_option().ok_or_else(|| {
            to_connect_error(ChangeError::Invalid("desired settings are required"))
        })?;
        let request_id = ctx
            .header("x-request-id")
            .and_then(|value| value.to_str().ok())
            .filter(|value| !value.is_empty() && value.len() <= 128)
            .map(str::to_owned);
        let snapshot = self
            .handle(
                expected_revision,
                from_proto(desired),
                request.reason,
                actor,
                request_id,
            )
            .await
            .map_err(to_connect_error)?;
        Response::ok(wire::SetProjectionSettingsResponse {
            settings: Some(to_proto(snapshot, self.overrides)).into(),
            ..Default::default()
        })
    }
}
