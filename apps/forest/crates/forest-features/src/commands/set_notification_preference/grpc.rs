use forest_grpc_interface::{SetNotificationPreferenceRequest, SetNotificationPreferenceResponse};
use forest_grpc_mapping::notifications as wire;
use tonic::{Request, Response, Status};

use super::SetNotificationPreference;

impl SetNotificationPreference {
    pub async fn grpc(
        &self,
        request: Request<SetNotificationPreferenceRequest>,
    ) -> Result<Response<SetNotificationPreferenceResponse>, Status> {
        let user_id = self
            .auth
            .notification_preference_owner(request.extensions())?;
        let req = request.into_inner();
        let (kind, channel) = wire::preference_key(req.notification_type(), req.channel());
        let record = self
            .handle(&user_id, kind, channel, req.enabled)
            .await
            .map_err(wire::to_status)?;
        Ok(Response::new(SetNotificationPreferenceResponse {
            preference: Some(wire::preference(record)),
        }))
    }
}
