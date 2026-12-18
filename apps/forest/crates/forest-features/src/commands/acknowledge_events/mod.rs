mod grpc;

use forest_infrastructure::runtime::authorize::Authorizer;
use forest_persistence::repositories::event_subscriptions::{
    EventSubscriptions, EventSubscriptionsError,
};

#[derive(Clone)]
pub struct AcknowledgeEvents {
    subscriptions: EventSubscriptions,
    auth: Authorizer,
}

impl AcknowledgeEvents {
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
        sequence: i64,
    ) -> Result<i64, EventSubscriptionsError> {
        self.subscriptions
            .acknowledge(organisation, name, sequence)
            .await
    }
}
