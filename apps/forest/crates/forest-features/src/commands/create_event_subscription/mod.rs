mod grpc;

use forest_infrastructure::runtime::authorize::Authorizer;
use forest_persistence::repositories::event_subscriptions::{
    CreateSubscriptionParams, EventSubscriptions, EventSubscriptionsError, SubscriptionRecord,
};

#[derive(Clone)]
pub struct CreateEventSubscription {
    subscriptions: EventSubscriptions,
    auth: Authorizer,
}

impl CreateEventSubscription {
    pub fn new(subscriptions: EventSubscriptions, auth: Authorizer) -> Self {
        Self {
            subscriptions,
            auth,
        }
    }

    pub async fn handle(
        &self,
        params: CreateSubscriptionParams,
    ) -> Result<SubscriptionRecord, EventSubscriptionsError> {
        self.subscriptions.create(params).await
    }
}
