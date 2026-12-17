mod grpc;

use forest_infrastructure::runtime::authorize::Authorizer;
use forest_persistence::repositories::event_subscriptions::{
    EventSubscriptions, EventSubscriptionsError,
};

#[derive(Clone)]
pub struct DeleteEventSubscription {
    subscriptions: EventSubscriptions,
    auth: Authorizer,
}

impl DeleteEventSubscription {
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
    ) -> Result<(), EventSubscriptionsError> {
        self.subscriptions.delete(organisation, name).await
    }
}
