use forest_features::{
    CreateEventSubscription, DeleteEventSubscription, ListEventSubscriptions,
    UpdateEventSubscription,
};
use forest_infrastructure::runtime::authorize::Authorizer;
use forest_persistence::repositories::event_subscriptions::{
    EventSubscriptions, PgEventSubscriptions,
};

use super::State;
use crate::grpc::authorize::ServerAuthorizer;

pub struct EventSubscriptionFeatures {
    pub create: CreateEventSubscription,
    pub update: UpdateEventSubscription,
    pub delete: DeleteEventSubscription,
    pub list: ListEventSubscriptions,
}

pub trait EventSubscriptionFeaturesState {
    fn event_subscriptions(&self) -> EventSubscriptions;
    fn event_subscription_features(&self) -> EventSubscriptionFeatures;
}

impl EventSubscriptionFeaturesState for State {
    fn event_subscriptions(&self) -> EventSubscriptions {
        EventSubscriptions::new(PgEventSubscriptions::new(self.db.clone()))
    }

    fn event_subscription_features(&self) -> EventSubscriptionFeatures {
        let subscriptions = self.event_subscriptions();
        let auth = Authorizer::new(ServerAuthorizer::new(self.db.clone()));
        EventSubscriptionFeatures {
            create: CreateEventSubscription::new(subscriptions.clone(), auth.clone()),
            update: UpdateEventSubscription::new(subscriptions.clone(), auth.clone()),
            delete: DeleteEventSubscription::new(subscriptions.clone(), auth.clone()),
            list: ListEventSubscriptions::new(subscriptions, auth),
        }
    }
}
