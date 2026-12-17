use forest_grpc_interface::{UpdateEventSubscriptionRequest, UpdateEventSubscriptionResponse};
use forest_grpc_mapping::event_subscriptions as wire;
use forest_persistence::repositories::event_subscriptions::UpdateSubscriptionParams;
use tonic::{Request, Response, Status};

use super::UpdateEventSubscription;

impl UpdateEventSubscription {
    pub async fn grpc(
        &self,
        request: Request<UpdateEventSubscriptionRequest>,
    ) -> Result<Response<UpdateEventSubscriptionResponse>, Status> {
        let actor = self.auth.actor(request.extensions())?;
        let req = request.into_inner();
        self.auth
            .require_subscription_name_access(&actor, &req.name)?;
        self.auth
            .require_org_member(&actor, &req.organisation)
            .await?;

        let record = self
            .handle(
                &req.organisation,
                &req.name,
                UpdateSubscriptionParams {
                    status: req.status,
                    update_filters: req.update_filters,
                    resource_types: req.resource_types,
                    actions: req.actions,
                    projects: req.projects,
                },
            )
            .await
            .map_err(|e| wire::to_status(e, "update event subscription"))?;

        Ok(Response::new(UpdateEventSubscriptionResponse {
            subscription: Some(wire::to_proto(record)),
        }))
    }
}
