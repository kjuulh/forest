mod grpc;

use forest_infrastructure::runtime::authorize::Authorizer;
use forest_persistence::repositories::event_subscriptions::{
    EventSubscriptions, EventSubscriptionsError, SubscriptionRecord,
};

#[derive(Clone)]
pub struct ListEventSubscriptions {
    subscriptions: EventSubscriptions,
    auth: Authorizer,
}

impl ListEventSubscriptions {
    pub fn new(subscriptions: EventSubscriptions, auth: Authorizer) -> Self {
        Self {
            subscriptions,
            auth,
        }
    }

    pub async fn handle(
        &self,
        organisation: &str,
    ) -> Result<Vec<SubscriptionRecord>, EventSubscriptionsError> {
        self.subscriptions.list(organisation).await
    }
}
