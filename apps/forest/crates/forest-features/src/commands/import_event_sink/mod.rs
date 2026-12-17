mod grpc;

use forest_domain::event_sinks::{self, Definition, EventSink, EventSinkCommand, stream_id};
use forest_infrastructure::{
    ports::{clock::Clock, secret_refs::SecretRefs},
    runtime::authorize::Authorizer,
};
use forest_persistence::{
    projections::event_sinks::EventSinkRows,
    repositories::{
        event_sinks::{EventSinkRecord, EventSinks, EventSinksError},
        organisations::Organisations,
    },
};
use forest_pipeline::{CommandPipeline, Outcome, handled};
use uuid::Uuid;

#[derive(Clone)]
pub struct ImportEventSink {
    pipeline: CommandPipeline,
    sinks: EventSinks,
    organisations: Organisations,
    secrets: SecretRefs,
    clock: Clock,
    auth: Authorizer,
}

impl ImportEventSink {
    pub fn new(
        pipeline: CommandPipeline,
        sinks: EventSinks,
        organisations: Organisations,
        secrets: SecretRefs,
        clock: Clock,
        auth: Authorizer,
    ) -> Self {
        Self {
            pipeline,
            sinks,
            organisations,
            secrets,
            clock,
            auth,
        }
    }

    /// Returns the sink and whether anything was recorded: false when this name already had the
    /// id, including when it has been deleted since.
    pub async fn handle(
        &self,
        organisation: &str,
        name: &str,
        id: Uuid,
        definition: Definition,
        created_by: &str,
    ) -> Result<(Option<EventSinkRecord>, bool), EventSinksError> {
        event_sinks::validate_name(name).map_err(EventSinksError::from_domain)?;
        self.organisations.ensure(organisation).await?;

        let stream = stream_id(organisation, name);
        let current = self
            .pipeline
            .store()
            .load_or_default::<EventSink>(&stream)
            .await?;
        if current.state.ids.contains(&id.to_string()) {
            return Ok((self.sinks.get(organisation, name).await?, false));
        }
        if let Some((org, other)) = self.sinks.id_in_use(id).await?
            && (org != organisation || other != name)
        {
            return Err(EventSinksError::AlreadyExists(format!(
                "the id {id} already belongs to another event sink"
            )));
        }

        let definition = super::checked_definition(organisation, definition, &self.secrets).await?;
        let command = EventSinkCommand::Import {
            id: id.to_string(),
            organisation: organisation.to_string(),
            name: name.to_string(),
            definition,
            by: created_by.to_string(),
            at: self.clock.now(),
        };
        let decided = handled(command, &current).map_err(|e| EventSinksError::refused(e, name));
        let version = current.version;
        let outcome = self
            .pipeline
            .record_loaded_in(
                "import_event_sink",
                &stream,
                None,
                current.state,
                version,
                decided,
                EventSinkRows,
            )
            .await?;
        let imported = match outcome {
            Outcome::Refused(e) => return Err(e),
            Outcome::Recorded(_) => true,
            Outcome::Unchanged(_) => false,
        };
        let record = self
            .sinks
            .get(organisation, name)
            .await?
            .ok_or_else(|| EventSinksError::NotFound(format!("event sink '{name}'")))?;
        Ok((Some(record), imported))
    }
}
