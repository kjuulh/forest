use forest_grpc_interface::{
    GetNotificationPreferencesRequest, GetNotificationPreferencesResponse,
};
use forest_grpc_mapping::notifications as wire;
use tonic::{Request, Response, Status};

use super::GetNotificationPreferences;

impl GetNotificationPreferences {
    pub async fn grpc(
        &self,
        request: Request<GetNotificationPreferencesRequest>,
    ) -> Result<Response<GetNotificationPreferencesResponse>, Status> {
        let user_id = self
            .auth
            .notification_preference_owner(request.extensions())?;
        let records = self.handle(&user_id).await.map_err(wire::to_status)?;
        Ok(Response::new(wire::preferences(records)))
    }
}
