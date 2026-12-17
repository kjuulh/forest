use forest_grpc_interface::{
    GetNotificationPreferencesResponse, GetUserNotificationPreferencesRequest,
};
use forest_grpc_mapping::notifications as wire;
use tonic::{Request, Response, Status};
use uuid::Uuid;

use super::GetUserNotificationPreferences;

impl GetUserNotificationPreferences {
    pub async fn grpc(
        &self,
        request: Request<GetUserNotificationPreferencesRequest>,
    ) -> Result<Response<GetNotificationPreferencesResponse>, Status> {
        let actor = self.auth.actor(request.extensions())?;
        // Delivery services read explicit preferences before routing personal notifications.
        self.auth
            .require_service_account(&actor)
            .await
            .map_err(|_| {
                Status::permission_denied(
                    "only service accounts may read another user's notification preferences",
                )
            })?;
        let user_id = request
            .into_inner()
            .user_id
            .parse::<Uuid>()
            .map_err(|_| Status::invalid_argument("invalid user_id"))?;
        let records = self.handle(&user_id).await.map_err(wire::to_status)?;
        Ok(Response::new(wire::preferences(records)))
    }
}
