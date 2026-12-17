mod grpc;

use forest_domain::event_sinks::{self, EventSinkCommand, stream_id};
use forest_infrastructure::{ports::clock::Clock, runtime::authorize::Authorizer};
use forest_persistence::{
    projections::event_sinks::EventSinkRows,
    repositories::{actor_labels::ActorLabels, event_sinks::EventSinksError},
};
use forest_pipeline::{CommandPipeline, Outcome, handled};

#[derive(Clone)]
pub struct DeleteEventSink {
    pipeline: CommandPipeline,
    clock: Clock,
    auth: Authorizer,
    actors: ActorLabels,
}

impl DeleteEventSink {
    pub fn new(
        pipeline: CommandPipeline,
        clock: Clock,
        auth: Authorizer,
        actors: ActorLabels,
    ) -> Self {
        Self {
            pipeline,
            clock,
            auth,
            actors,
        }
    }

    pub async fn handle(
        &self,
        organisation: &str,
        name: &str,
        by: &str,
    ) -> Result<(), EventSinksError> {
        event_sinks::validate_name(name).map_err(EventSinksError::from_domain)?;
        let outcome = self
            .pipeline
            .record_in(
                "delete_event_sink",
                &stream_id(organisation, name),
                None,
                |root| {
                    let command = EventSinkCommand::Delete {
                        by: by.to_string(),
                        at: self.clock.now(),
                    };
                    handled(command, root).map_err(|e| EventSinksError::refused(e, name))
                },
                EventSinkRows,
            )
            .await?;
        match outcome {
            Outcome::Refused(e) => Err(e),
            Outcome::Recorded(_) | Outcome::Unchanged(_) => Ok(()),
        }
    }
}
