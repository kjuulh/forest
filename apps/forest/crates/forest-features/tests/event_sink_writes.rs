//! Event-sink writes against the real event store and projection, with a secret port that lands a
//! concurrent writer during the command's prechecks.

use chrono::Utc;
use forest_domain::event_sinks::{
    Changes, Definition, EventSink, EventSinkCommand, Filters, stream_id,
};
use forest_domain::identity::Actor;
use forest_features::{ImportEventSink, UpdateEventSink};
use forest_infrastructure::{
    ports::{
        clock::Clock,
        secret_refs::{SecretRefReads, SecretRefs},
    },
    runtime::authorize::{AuthorizePort, Authorizer},
};
use forest_persistence::{
    projections::event_sinks::EventSinkRows,
    repositories::{
        actor_labels::{ActorLabels, PgActorLabels},
        event_sinks::{EventSinks, EventSinksError, PgEventSinks},
        organisations::{Organisations, PgOrganisations},
    },
};
use forest_pipeline::{CommandPipeline, Outcome, handled};
use mire::EventStore;
use sqlx::PgPool;
use tokio::sync::Mutex;
use tonic::Status;
use uuid::Uuid;

fn definition(enabled: bool) -> Definition {
    Definition {
        sink: "dash0".into(),
        credential: Some("dash0-ingest".into()),
        filters: Filters::default(),
        mapping: "#{}".into(),
        enabled,
    }
}

struct UnusedAuth;

#[async_trait::async_trait]
impl AuthorizePort for UnusedAuth {
    async fn require_intent_access(&self, _: &Actor, _: Uuid) -> Result<(), Status> {
        unreachable!()
    }

    async fn require_intent_in_project(&self, _: Uuid, _: &str, _: &str) -> Result<(), Status> {
        unreachable!()
    }

    async fn require_artifact_access(&self, _: &Actor, _: Uuid) -> Result<(), Status> {
        unreachable!()
    }
    async fn require_component_read(&self, _: &Actor, _: &str, _: &str) -> Result<(), Status> {
        unreachable!()
    }

    async fn require_org_read(&self, _: &Actor, _: &str) -> Result<(), Status> {
        unreachable!()
    }

    async fn component_is_public(&self, _: &str, _: &str) -> Result<bool, Status> {
        unreachable!()
    }

    fn actor(&self, _extensions: &axum::http::Extensions) -> Result<Actor, Status> {
        Err(Status::unauthenticated("unused"))
    }

    fn require_authenticated(&self, _extensions: &axum::http::Extensions) -> Result<(), Status> {
        Ok(())
    }

    async fn require_policy_admin(
        &self,
        _actor: &Actor,
        _organisation: &str,
    ) -> Result<(), Status> {
        Ok(())
    }

    async fn require_visibility_admin(
        &self,
        _actor: &Actor,
        _organisation: &str,
    ) -> Result<(), Status> {
        Ok(())
    }

    async fn require_org_member(&self, _actor: &Actor, _organisation: &str) -> Result<(), Status> {
        Ok(())
    }

    fn require_subscription_name_access(&self, _actor: &Actor, _name: &str) -> Result<(), Status> {
        Ok(())
    }

    async fn require_notification_organisation(
        &self,
        _actor: Option<&Actor>,
        _requested: Option<String>,
    ) -> Result<Option<String>, Status> {
        panic!("event-sink writes do not authorize notification access")
    }

    async fn require_org_admin(&self, _actor: &Actor, _organisation: &str) -> Result<(), Status> {
        Ok(())
    }

    async fn require_service_account(&self, _actor: &Actor) -> Result<(), Status> {
        Ok(())
    }

    async fn require_org_member_by_id(&self, _actor: &Actor, _id: Uuid) -> Result<(), Status> {
        Ok(())
    }

    async fn require_org_admin_by_id(&self, _actor: &Actor, _id: Uuid) -> Result<(), Status> {
        Ok(())
    }

    async fn can_change_visibility(
        &self,
        _actor: &Actor,
        _organisation: &str,
    ) -> Result<bool, Status> {
        Ok(false)
    }

    fn claims_user(&self, _extensions: &axum::http::Extensions) -> Result<Uuid, Status> {
        Err(Status::unauthenticated("unused"))
    }

    fn has_user_session(&self, _extensions: &axum::http::Extensions) -> bool {
        false
    }
}

/// A secret port whose check runs a concurrent writer once: the writer lands between the
/// command's prechecks and its record.
struct WriteDuringCheck {
    pipeline: CommandPipeline,
    stream: String,
    writer: Mutex<Option<EventSinkCommand>>,
}

#[async_trait::async_trait]
impl SecretRefReads for WriteDuringCheck {
    async fn exists(&self, _organisation: &str, _name: &str) -> anyhow::Result<bool> {
        if let Some(command) = self.writer.lock().await.take() {
            let outcome = self
                .pipeline
                .record_in(
                    "concurrent_write",
                    &self.stream,
                    None,
                    |root| handled(command, root),
                    EventSinkRows,
                )
                .await
                .expect("concurrent write");
            assert!(matches!(outcome, Outcome::Recorded(_)));
        }
        Ok(true)
    }
}

struct World {
    pool: PgPool,
    pipeline: CommandPipeline,
    organisation: String,
    stream: String,
}

impl World {
    async fn new() -> Self {
        let url = std::env::var("DATABASE_URL").expect("DATABASE_URL points at the test database");
        let pool = PgPool::connect(&url).await.unwrap();
        let events = EventStore::new(pool.clone());
        events.migrate().await.unwrap();
        let organisation = format!("es-{}", Uuid::now_v7());
        sqlx::query("INSERT INTO organisations (id, name) VALUES ($1, $2)")
            .bind(Uuid::now_v7())
            .bind(&organisation)
            .execute(&pool)
            .await
            .unwrap();
        let pipeline = CommandPipeline::new(events);
        let stream = stream_id(&organisation, "dash0");
        let command = EventSinkCommand::Create {
            id: Uuid::now_v7().to_string(),
            organisation: organisation.clone(),
            name: "dash0".into(),
            definition: definition(true),
            by: "alice".into(),
            at: Utc::now(),
        };
        let outcome = pipeline
            .record_in(
                "create",
                &stream,
                None,
                |root| handled(command, root),
                EventSinkRows,
            )
            .await
            .unwrap();
        assert!(matches!(outcome, Outcome::Recorded(_)));
        Self {
            pool,
            pipeline,
            organisation,
            stream,
        }
    }

    fn secrets(&self, concurrent: Option<EventSinkCommand>) -> SecretRefs {
        SecretRefs::new(WriteDuringCheck {
            pipeline: self.pipeline.clone(),
            stream: self.stream.clone(),
            writer: Mutex::new(concurrent),
        })
    }

    fn update(&self, concurrent: Option<EventSinkCommand>) -> UpdateEventSink {
        UpdateEventSink::new(
            self.pipeline.clone(),
            EventSinks::new(PgEventSinks::new(self.pool.clone())),
            self.secrets(concurrent),
            Clock::system(),
            Authorizer::new(UnusedAuth),
            ActorLabels::new(PgActorLabels::new(self.pool.clone())),
        )
    }

    fn import(&self, concurrent: Option<EventSinkCommand>) -> ImportEventSink {
        ImportEventSink::new(
            self.pipeline.clone(),
            EventSinks::new(PgEventSinks::new(self.pool.clone())),
            Organisations::new(PgOrganisations::new(self.pool.clone())),
            self.secrets(concurrent),
            Clock::system(),
            Authorizer::new(UnusedAuth),
        )
    }
}

fn concurrent_configure() -> EventSinkCommand {
    EventSinkCommand::Configure {
        definition: definition(false),
        by: "bob".into(),
        at: Utc::now(),
    }
}

fn concurrent_delete() -> EventSinkCommand {
    EventSinkCommand::Delete {
        by: "bob".into(),
        at: Utc::now(),
    }
}

#[tokio::test]
async fn an_unchanged_update_written_during_prechecks_stays_a_no_op() {
    let world = World::new().await;
    let update = world.update(Some(concurrent_configure()));

    let record = update
        .handle(
            &world.organisation,
            "dash0",
            Changes::default(),
            None,
            "alice",
        )
        .await
        .expect("an unchanged update is a no-op even after a concurrent write landed");

    assert!(!record.definition.enabled);
    assert_eq!(record.revision, 2);
}

#[tokio::test]
async fn a_changed_update_written_during_prechecks_is_a_conflict() {
    let world = World::new().await;
    let update = world.update(Some(concurrent_configure()));

    let err = update
        .handle(
            &world.organisation,
            "dash0",
            Changes {
                mapping: Some("#{ body: event.project }".into()),
                ..Changes::default()
            },
            None,
            "alice",
        )
        .await
        .expect_err("a changed update must conflict with the concurrent write");

    assert!(matches!(err, EventSinksError::Conflict), "got {err:?}");
}

#[tokio::test]
async fn a_refused_import_written_during_prechecks_keeps_its_refusal() {
    let world = World::new().await;
    let import = world.import(Some(concurrent_configure()));

    let err = import
        .handle(
            &world.organisation,
            "dash0",
            Uuid::now_v7(),
            definition(true),
            "service-account",
        )
        .await
        .expect_err("an active name and a new id is refused");

    assert!(
        matches!(err, EventSinksError::AlreadyExists(_)),
        "got {err:?}"
    );
}

#[tokio::test]
async fn a_refused_import_does_not_reload_a_sink_deleted_during_prechecks() {
    let world = World::new().await;
    let import = world.import(Some(concurrent_delete()));

    let err = import
        .handle(
            &world.organisation,
            "dash0",
            Uuid::now_v7(),
            definition(true),
            "service-account",
        )
        .await
        .expect_err("the decision is made on the loaded root, not on a reload");

    assert!(
        matches!(err, EventSinksError::AlreadyExists(_)),
        "got {err:?}"
    );
    let events = EventStore::new(world.pool.clone());
    let stored = events
        .load_or_default::<EventSink>(&world.stream)
        .await
        .unwrap();
    assert_eq!(stored.version, 2);
}
