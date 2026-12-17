mod grpc;

use forest_infrastructure::runtime::authorize::Authorizer;
use forest_persistence::repositories::event_sinks::{EventSinkRecord, EventSinks, EventSinksError};
use uuid::Uuid;

pub enum Lookup<'a> {
    Name(&'a str),
    Id(Uuid),
}

#[derive(Clone)]
pub struct GetEventSink {
    sinks: EventSinks,
    auth: Authorizer,
}

impl GetEventSink {
    pub fn new(sinks: EventSinks, auth: Authorizer) -> Self {
        Self { sinks, auth }
    }

    pub async fn handle(
        &self,
        organisation: &str,
        lookup: Lookup<'_>,
    ) -> Result<EventSinkRecord, EventSinksError> {
        let found = match lookup {
            Lookup::Name(name) => self.sinks.get(organisation, name).await?,
            Lookup::Id(id) => self.sinks.get_by_id(organisation, id).await?,
        };
        found.ok_or_else(|| EventSinksError::NotFound("event sink".into()))
    }
}
