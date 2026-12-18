mod error;
mod grpc;

pub use error::SubscribeDurableError;
use forest_infrastructure::runtime::authorize::Authorizer;
use forest_persistence::repositories::{
    event_subscriptions::EventSubscriptions, org_event_log::OrgEventFilter,
};

use super::subscribe_events::{EventStream, OrgEventFeed};

#[derive(Clone)]
pub struct SubscribeDurable {
    subscriptions: EventSubscriptions,
    feed: OrgEventFeed,
    auth: Authorizer,
}

impl SubscribeDurable {
    pub fn new(subscriptions: EventSubscriptions, feed: OrgEventFeed, auth: Authorizer) -> Self {
        Self {
            subscriptions,
            feed,
            auth,
        }
    }

    pub async fn handle(
        &self,
        organisation: String,
        name: &str,
    ) -> Result<EventStream, SubscribeDurableError> {
        let sub = self
            .subscriptions
            .get(&organisation, name)
            .await?
            .ok_or(SubscribeDurableError::NotFound)?;
        if sub.status != "active" {
            return Err(SubscribeDurableError::Inactive(sub.status));
        }
        let mut projects = sub.projects;
        let project = if projects.len() == 1 {
            projects.pop()
        } else {
            None
        };
        let filter = OrgEventFilter {
            organisation,
            project,
            resource_types: sub.resource_types,
            actions: sub.actions,
        };
        Ok(self.feed.stream(filter, sub.cursor, true))
    }
}
