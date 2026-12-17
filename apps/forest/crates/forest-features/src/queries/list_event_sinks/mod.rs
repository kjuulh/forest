mod grpc;

use forest_infrastructure::runtime::authorize::Authorizer;
use forest_persistence::repositories::event_sinks::{
    EventSinkRecord, EventSinks, EventSinksError, Matching,
};

#[derive(Clone)]
pub struct ListEventSinks {
    sinks: EventSinks,
    auth: Authorizer,
}

impl ListEventSinks {
    pub fn new(sinks: EventSinks, auth: Authorizer) -> Self {
        Self { sinks, auth }
    }

    /// `None` lists every organisation's sinks; callers must have checked the caller may see them
    /// all. A `matching` filter keeps only enabled sinks whose filters match the event.
    pub async fn handle(
        &self,
        organisation: Option<&str>,
        matching: Option<Matching<'_>>,
    ) -> Result<Vec<EventSinkRecord>, EventSinksError> {
        let sinks = self.sinks.list(organisation).await?;
        Ok(match matching {
            None => sinks,
            Some(m) => sinks
                .into_iter()
                .filter(|s| {
                    s.definition.enabled
                        && s.definition
                            .filters
                            .matches(m.project, m.environment, m.event_type)
                })
                .collect(),
        })
    }
}
