use forest_domain::identity::Actor;
use forest_grpc_interface::{CreateEventSubscriptionRequest, CreateEventSubscriptionResponse};
use forest_grpc_mapping::event_subscriptions as wire;
use forest_persistence::repositories::event_subscriptions::CreateSubscriptionParams;
use tonic::{Request, Response, Status};

use super::CreateEventSubscription;

impl CreateEventSubscription {
    pub async fn grpc(
        &self,
        request: Request<CreateEventSubscriptionRequest>,
    ) -> Result<Response<CreateEventSubscriptionResponse>, Status> {
        let actor = self.auth.actor(request.extensions())?;
        let req = request.into_inner();
        self.auth
            .require_subscription_name_access(&actor, &req.name)?;
        self.auth
            .require_org_member(&actor, &req.organisation)
            .await?;

        let (created_by_app_id, created_by_user_id) = match actor {
            Actor::App { app_id, .. } => (Some(app_id), None),
            Actor::User { user_id } => (None, Some(user_id)),
            Actor::ServiceAccount { .. } => (None, None),
        };

        let record = self
            .handle(CreateSubscriptionParams {
                organisation: req.organisation,
                name: req.name,
                resource_types: req.resource_types,
                actions: req.actions,
                projects: req.projects,
                created_by_app_id,
                created_by_user_id,
                from_latest: req.from_latest,
            })
            .await
            .map_err(|e| wire::to_status(e, "create event subscription"))?;

        Ok(Response::new(CreateEventSubscriptionResponse {
            subscription: Some(wire::to_proto(record)),
        }))
    }
}
