mod grpc;

use forest_infrastructure::runtime::authorize::Authorizer;
use forest_persistence::repositories::event_subscriptions::{
    EventSubscriptions, EventSubscriptionsError, SubscriptionRecord, UpdateSubscriptionParams,
};

#[derive(Clone)]
pub struct UpdateEventSubscription {
    subscriptions: EventSubscriptions,
    auth: Authorizer,
}

impl UpdateEventSubscription {
    pub fn new(subscriptions: EventSubscriptions, auth: Authorizer) -> Self {
        Self {
            subscriptions,
            auth,
        }
    }

    pub async fn handle(
        &self,
        organisation: &str,
        name: &str,
        params: UpdateSubscriptionParams,
    ) -> Result<SubscriptionRecord, EventSubscriptionsError> {
        self.subscriptions.update(organisation, name, params).await
    }
}
