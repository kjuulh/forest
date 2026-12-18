use forest_features::{
    AcknowledgeEvents, ListIntegrationEvents, OrgEventFeed, SubscribeDurable, SubscribeEvents,
};
use forest_infrastructure::{ports::org_events::OrgEventWake, runtime::authorize::Authorizer};
use forest_persistence::repositories::{
    integration_events::{IntegrationEventReads, PgIntegrationEventReads},
    org_event_log::{OrgEventLog, PgOrgEventLog},
};

use super::{EventSubscriptionFeaturesState, State};
use crate::grpc::authorize::ServerAuthorizer;

pub struct EventFeatures {
    pub subscribe: SubscribeEvents,
    pub subscribe_durable: SubscribeDurable,
    pub acknowledge: AcknowledgeEvents,
    pub list_integration: ListIntegrationEvents,
}

pub trait EventFeaturesState {
    fn event_features(&self) -> EventFeatures;
}

impl EventFeaturesState for State {
    fn event_features(&self) -> EventFeatures {
        let auth = Authorizer::new(ServerAuthorizer::new(self.db.clone()));
        let subscriptions = self.event_subscriptions();
        let log = OrgEventLog::new(PgOrgEventLog::new(self.db.clone()));
        let feed = OrgEventFeed::new(log, OrgEventWake::new(self.nats.clone()));
        let integration_events =
            IntegrationEventReads::new(PgIntegrationEventReads::new(self.db.clone()));

        EventFeatures {
            subscribe: SubscribeEvents::new(feed.clone(), auth.clone()),
            subscribe_durable: SubscribeDurable::new(subscriptions.clone(), feed, auth.clone()),
            acknowledge: AcknowledgeEvents::new(subscriptions, auth.clone()),
            list_integration: ListIntegrationEvents::new(integration_events, auth),
        }
    }
}
