mod grpc;

use forest_domain::event_sinks::{self, Definition, EventSinkCommand, stream_id};
use forest_infrastructure::{
    ports::{clock::Clock, secret_refs::SecretRefs},
    runtime::authorize::Authorizer,
};
use forest_persistence::{
    projections::event_sinks::EventSinkRows,
    repositories::{
        actor_labels::ActorLabels,
        event_sinks::{EventSinkRecord, EventSinks, EventSinksError},
        organisations::Organisations,
    },
};
use forest_pipeline::{CommandPipeline, Outcome, handled};
use uuid::Uuid;

#[derive(Clone)]
pub struct CreateEventSink {
    pipeline: CommandPipeline,
    sinks: EventSinks,
    organisations: Organisations,
    secrets: SecretRefs,
    clock: Clock,
    auth: Authorizer,
    actors: ActorLabels,
}

impl CreateEventSink {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        pipeline: CommandPipeline,
        sinks: EventSinks,
        organisations: Organisations,
        secrets: SecretRefs,
        clock: Clock,
        auth: Authorizer,
        actors: ActorLabels,
    ) -> Self {
        Self {
            pipeline,
            sinks,
            organisations,
            secrets,
            clock,
            auth,
            actors,
        }
    }

    pub async fn handle(
        &self,
        organisation: &str,
        name: &str,
        definition: Definition,
        by: &str,
    ) -> Result<EventSinkRecord, EventSinksError> {
        event_sinks::validate_name(name).map_err(EventSinksError::from_domain)?;
        self.organisations.ensure(organisation).await?;
        let definition = super::checked_definition(organisation, definition, &self.secrets).await?;

        let outcome = self
            .pipeline
            .record_in(
                "create_event_sink",
                &stream_id(organisation, name),
                None,
                |root| {
                    let command = EventSinkCommand::Create {
                        id: Uuid::now_v7().to_string(),
                        organisation: organisation.to_string(),
                        name: name.to_string(),
                        definition,
                        by: by.to_string(),
                        at: self.clock.now(),
                    };
                    handled(command, root).map_err(|e| EventSinksError::refused(e, name))
                },
                EventSinkRows,
            )
            .await?;
        match outcome {
            Outcome::Refused(e) => return Err(e),
            Outcome::Recorded(_) | Outcome::Unchanged(_) => {}
        }

        self.sinks
            .get(organisation, name)
            .await?
            .ok_or_else(|| EventSinksError::NotFound(format!("event sink '{name}'")))
    }
}
