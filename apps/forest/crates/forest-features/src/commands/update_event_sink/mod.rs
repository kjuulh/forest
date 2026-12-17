mod grpc;

use forest_domain::event_sinks::{
    self, Changes, EventSink, EventSinkCommand, EventSinkStatus, stream_id,
};
use forest_infrastructure::{
    ports::{clock::Clock, secret_refs::SecretRefs},
    runtime::authorize::Authorizer,
};
use forest_persistence::{
    projections::event_sinks::EventSinkRows,
    repositories::{
        actor_labels::ActorLabels,
        event_sinks::{EventSinkRecord, EventSinks, EventSinksError},
    },
};
use forest_pipeline::{CommandPipeline, Outcome, handled};

#[derive(Clone)]
pub struct UpdateEventSink {
    pipeline: CommandPipeline,
    sinks: EventSinks,
    secrets: SecretRefs,
    clock: Clock,
    auth: Authorizer,
    actors: ActorLabels,
}

impl UpdateEventSink {
    pub fn new(
        pipeline: CommandPipeline,
        sinks: EventSinks,
        secrets: SecretRefs,
        clock: Clock,
        auth: Authorizer,
        actors: ActorLabels,
    ) -> Self {
        Self {
            pipeline,
            sinks,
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
        changes: Changes,
        expected_revision: Option<i64>,
        by: &str,
    ) -> Result<EventSinkRecord, EventSinksError> {
        event_sinks::validate_name(name).map_err(EventSinksError::from_domain)?;

        let stream = stream_id(organisation, name);
        let current = self
            .pipeline
            .store()
            .load_or_default::<EventSink>(&stream)
            .await?;
        if expected_revision.is_some_and(|r| r != current.version) {
            return Err(EventSinksError::Conflict);
        }
        if current.state.status != EventSinkStatus::Active {
            return Err(EventSinksError::NotFound(format!("event sink '{name}'")));
        }

        let definition = super::checked_definition(
            organisation,
            changes.apply_to(&current.state.definition),
            &self.secrets,
        )
        .await?;
        let command = EventSinkCommand::Configure {
            definition,
            by: by.to_string(),
            at: self.clock.now(),
        };
        let decided = handled(command, &current).map_err(|e| EventSinksError::refused(e, name));
        let version = current.version;
        let outcome = self
            .pipeline
            .record_loaded_in(
                "update_event_sink",
                &stream,
                None,
                current.state,
                version,
                decided,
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
