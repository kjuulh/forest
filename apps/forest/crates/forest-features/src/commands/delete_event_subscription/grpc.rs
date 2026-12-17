use forest_grpc_interface::{DeleteEventSubscriptionRequest, DeleteEventSubscriptionResponse};
use forest_grpc_mapping::event_subscriptions as wire;
use tonic::{Request, Response, Status};

use super::DeleteEventSubscription;

impl DeleteEventSubscription {
    pub async fn grpc(
        &self,
        request: Request<DeleteEventSubscriptionRequest>,
    ) -> Result<Response<DeleteEventSubscriptionResponse>, Status> {
        let actor = self.auth.actor(request.extensions())?;
        let req = request.into_inner();
        self.auth
            .require_subscription_name_access(&actor, &req.name)?;
        self.auth
            .require_org_member(&actor, &req.organisation)
            .await?;

        self.handle(&req.organisation, &req.name)
            .await
            .map_err(|e| wire::to_status(e, "delete event subscription"))?;

        Ok(Response::new(DeleteEventSubscriptionResponse {}))
    }
}
