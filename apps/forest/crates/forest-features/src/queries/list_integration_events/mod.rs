mod grpc;

use forest_infrastructure::runtime::authorize::Authorizer;
use forest_persistence::repositories::integration_events::{IntegrationEventReads, StoredEvent};

#[derive(Clone)]
pub struct ListIntegrationEvents {
    events: IntegrationEventReads,
    auth: Authorizer,
}

impl ListIntegrationEvents {
    pub fn new(events: IntegrationEventReads, auth: Authorizer) -> Self {
        Self { events, auth }
    }

    pub async fn handle(
        &self,
        organisation: &str,
        project: Option<&str>,
        limit: i32,
    ) -> anyhow::Result<Vec<StoredEvent>> {
        let limit = if limit <= 0 { 20 } else { limit.min(100) };
        self.events
            .list_recent(organisation, project, i64::from(limit))
            .await
    }
}
