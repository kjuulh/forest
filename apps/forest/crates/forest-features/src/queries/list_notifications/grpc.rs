use forest_grpc_interface::{ListNotificationsRequest, ListNotificationsResponse};
use forest_grpc_mapping::notifications as wire;
use forest_persistence::repositories::notifications::Audience;
use tonic::{Request, Response, Status};

use super::ListNotifications;

impl ListNotifications {
    pub async fn grpc(
        &self,
        request: Request<ListNotificationsRequest>,
    ) -> Result<Response<ListNotificationsResponse>, Status> {
        let actor = self.auth.actor(request.extensions()).ok();
        let audience = match actor.as_ref() {
            Some(actor) => Audience::from_actor(actor),
            None => Audience::Personal(self.auth.user_claims().actor(request.extensions())?),
        };
        let req = request.into_inner();
        let organisation = self
            .auth
            .require_notification_organisation(actor.as_ref(), req.organisation)
            .await?;
        let limit = if req.page_size > 0 {
            i64::from(req.page_size)
        } else {
            50
        };
        let records = self
            .handle(
                &audience,
                organisation.as_deref(),
                req.project.as_deref(),
                limit,
            )
            .await
            .map_err(wire::to_status)?;
        Ok(Response::new(wire::list(records)))
    }
}
