use forest_grpc_interface::{
    ResetNotificationPreferenceRequest, ResetNotificationPreferenceResponse,
};
use forest_grpc_mapping::notifications as wire;
use tonic::{Request, Response, Status};

use super::ResetNotificationPreference;

impl ResetNotificationPreference {
    pub async fn grpc(
        &self,
        request: Request<ResetNotificationPreferenceRequest>,
    ) -> Result<Response<ResetNotificationPreferenceResponse>, Status> {
        let user_id = self
            .auth
            .notification_preference_owner(request.extensions())?;
        let req = request.into_inner();
        let (kind, channel) = wire::preference_key(req.notification_type(), req.channel());
        self.handle(&user_id, kind, channel)
            .await
            .map_err(wire::to_status)?;
        Ok(Response::new(ResetNotificationPreferenceResponse {}))
    }
}
