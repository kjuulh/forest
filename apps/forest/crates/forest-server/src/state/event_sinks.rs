//! The event-sink features, built from `State`.
//!
//! Only a `State` impl touches `State`: the gRPC impl asks for the feature group and nothing else
//! knows what it holds.

use forest_features::{
    CreateEventSink, DeleteEventSink, GetEventSink, ImportEventSink, ListEventSinks,
    UpdateEventSink,
};
use forest_infrastructure::{
    ports::{
        clock::Clock,
        secret_refs::{SecretRefReads, SecretRefs},
    },
    runtime::authorize::Authorizer,
};
use forest_persistence::repositories::{
    actor_labels::{ActorLabels, PgActorLabels},
    event_sinks::{EventSinks, PgEventSinks},
    organisations::{Organisations, PgOrganisations},
};
use forest_pipeline::CommandPipeline;

use super::State;
use crate::grpc::authorize::ServerAuthorizer;

#[derive(Clone)]
pub struct EventSinkFeatures {
    pub create: CreateEventSink,
    pub update: UpdateEventSink,
    pub delete: DeleteEventSink,
    pub import: ImportEventSink,
    pub get: GetEventSink,
    pub list: ListEventSinks,
}

pub trait EventSinkFeaturesState {
    fn event_sink_features(&self) -> EventSinkFeatures;
}

impl EventSinkFeaturesState for State {
    fn event_sink_features(&self) -> EventSinkFeatures {
        let auth = Authorizer::new(ServerAuthorizer::new(self.db.clone()));
        let sinks = EventSinks::new(PgEventSinks::new(self.db.clone()));
        let organisations = Organisations::new(PgOrganisations::new(self.db.clone()));
        let secrets = SecretRefs::new(StateSecretRefs(self.secret_store.clone()));
        let actors = ActorLabels::new(PgActorLabels::new(self.db.clone()));
        let pipeline = CommandPipeline::new(self.event_store.clone());
        EventSinkFeatures {
            create: CreateEventSink::new(
                pipeline.clone(),
                sinks.clone(),
                organisations.clone(),
                secrets.clone(),
                Clock::system(),
                auth.clone(),
                actors.clone(),
            ),
            update: UpdateEventSink::new(
                pipeline.clone(),
                sinks.clone(),
                secrets.clone(),
                Clock::system(),
                auth.clone(),
                actors.clone(),
            ),
            delete: DeleteEventSink::new(pipeline.clone(), Clock::system(), auth.clone(), actors),
            import: ImportEventSink::new(
                pipeline.clone(),
                sinks.clone(),
                organisations,
                secrets,
                Clock::system(),
                auth.clone(),
            ),
            get: GetEventSink::new(sinks.clone(), auth.clone()),
            list: ListEventSinks::new(sinks, auth),
        }
    }
}

pub(super) struct StateSecretRefs(pub(super) crate::secrets::SecretStore);

#[async_trait::async_trait]
impl SecretRefReads for StateSecretRefs {
    async fn exists(&self, organisation: &str, name: &str) -> anyhow::Result<bool> {
        self.0
            .get(organisation, name)
            .await
            .map(|found| found.is_some())
            .map_err(|e| anyhow::anyhow!("{e}"))
    }
}
