pub mod mapping;
pub mod projection;

use chrono::{DateTime, Utc};
use mire::{AggregateRoot, Command, EventStore, EventStoreError};
use sqlx::PgPool;
use uuid::Uuid;

use crate::domains::event_sink::{
    self, EventSink, EventSinkCommand, EventSinkError, EventSinkEvent,
};
pub use crate::domains::event_sink::{Changes, Definition, Filters};
use crate::secrets::SecretStore;

#[derive(Debug, thiserror::Error)]
pub enum SinkError {
    #[error("{0}")]
    Invalid(String),
    #[error("{0} not found")]
    NotFound(String),
    #[error("{0}")]
    AlreadyExists(String),
    #[error("the event sink changed while this request ran; read it again and retry")]
    Conflict,
    #[error(transparent)]
    Internal(#[from] anyhow::Error),
}

impl From<EventStoreError> for SinkError {
    fn from(e: EventStoreError) -> Self {
        match e {
            EventStoreError::ConcurrencyConflict { .. } => SinkError::Conflict,
            e => SinkError::Internal(anyhow::Error::new(e)),
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct EventSinkRecord {
    pub id: Uuid,
    pub organisation: String,
    pub name: String,
    pub definition: Definition,
    pub revision: i64,
    pub created_at: DateTime<Utc>,
    pub created_by: String,
    pub updated_at: DateTime<Utc>,
    pub updated_by: String,
}

pub struct Matching<'a> {
    pub project: &'a str,
    pub environment: &'a str,
    pub event_type: &'a str,
}

#[derive(Clone)]
pub struct EventSinkStore {
    db: PgPool,
    events: EventStore,
    secrets: SecretStore,
}

impl EventSinkStore {
    pub fn new(db: PgPool, events: EventStore, secrets: SecretStore) -> Self {
        Self {
            db,
            events,
            secrets,
        }
    }

    async fn checked(
        &self,
        organisation: &str,
        definition: Definition,
    ) -> Result<Definition, SinkError> {
        let definition = event_sink::normalise(definition).map_err(domain_error)?;
        mapping::compile(&definition.mapping)
            .map_err(|e| SinkError::Invalid(format!("the mapping does not compile: {e}")))?;
        if let Some(credential) = &definition.credential {
            let exists = self
                .secrets
                .get(organisation, credential)
                .await
                .map_err(|e| SinkError::Internal(anyhow::anyhow!("{e}")))?
                .is_some();
            if !exists {
                return Err(SinkError::Invalid(format!(
                    "the credential '{credential}' is not a secret of organisation {organisation}"
                )));
            }
        }
        Ok(definition)
    }

    async fn load(
        &self,
        organisation: &str,
        name: &str,
    ) -> Result<AggregateRoot<EventSink>, SinkError> {
        Ok(self
            .events
            .load_or_default::<EventSink>(&event_sink::stream_id(organisation, name))
            .await?)
    }

    async fn commit(
        &self,
        mut root: AggregateRoot<EventSink>,
        events: Vec<EventSinkEvent>,
        organisation: &str,
        name: &str,
    ) -> Result<(), SinkError> {
        if events.is_empty() {
            return Ok(());
        }
        let base = root.version;
        root.record_many(events.clone());
        let mut scope = self.events.begin_transaction().await?;
        scope.save(&mut root).await?;
        for (offset, event) in events.iter().enumerate() {
            projection::apply_event_sink(
                organisation,
                name,
                base + 1 + offset as i64,
                event,
                scope.tx(),
            )
            .await?;
        }
        scope.commit().await?;
        Ok(())
    }

    async fn current(&self, organisation: &str, name: &str) -> Result<EventSinkRecord, SinkError> {
        projection::get(&self.db, organisation, name)
            .await?
            .ok_or_else(|| SinkError::NotFound(format!("event sink '{name}'")))
    }

    pub async fn create(
        &self,
        organisation: &str,
        name: &str,
        definition: Definition,
        by: &str,
    ) -> Result<EventSinkRecord, SinkError> {
        event_sink::validate_name(name).map_err(domain_error)?;
        ensure_organisation(&self.db, organisation).await?;
        let definition = self.checked(organisation, definition).await?;
        let root = self.load(organisation, name).await?;
        let events = EventSinkCommand::Create {
            id: Uuid::now_v7().to_string(),
            organisation: organisation.to_string(),
            name: name.to_string(),
            definition,
            by: by.to_string(),
            at: Utc::now(),
        }
        .handle(&root.state)
        .map_err(|e| named_error(e, name))?;
        self.commit(root, events, organisation, name).await?;
        self.current(organisation, name).await
    }

    /// Returns whether anything was recorded: false when this name already
    /// had the id, including when it has been deleted since.
    pub async fn import(
        &self,
        organisation: &str,
        name: &str,
        id: Uuid,
        definition: Definition,
        created_by: &str,
    ) -> Result<(Option<EventSinkRecord>, bool), SinkError> {
        event_sink::validate_name(name).map_err(domain_error)?;
        ensure_organisation(&self.db, organisation).await?;
        let root = self.load(organisation, name).await?;
        if root.state.ids.contains(&id.to_string()) {
            return Ok((projection::get(&self.db, organisation, name).await?, false));
        }
        if let Some((org, other)) = projection::id_in_use(&self.db, id).await?
            && (org != organisation || other != name)
        {
            return Err(SinkError::AlreadyExists(format!(
                "the id {id} already belongs to another event sink"
            )));
        }
        let definition = self.checked(organisation, definition).await?;
        let events = EventSinkCommand::Import {
            id: id.to_string(),
            organisation: organisation.to_string(),
            name: name.to_string(),
            definition,
            by: created_by.to_string(),
            at: Utc::now(),
        }
        .handle(&root.state)
        .map_err(|e| named_error(e, name))?;
        let imported = !events.is_empty();
        self.commit(root, events, organisation, name).await?;
        Ok((Some(self.current(organisation, name).await?), imported))
    }

    pub async fn update(
        &self,
        organisation: &str,
        name: &str,
        changes: Changes,
        expected_revision: Option<i64>,
        by: &str,
    ) -> Result<EventSinkRecord, SinkError> {
        event_sink::validate_name(name).map_err(domain_error)?;
        let root = self.load(organisation, name).await?;
        if expected_revision.is_some_and(|r| r != root.version) {
            return Err(SinkError::Conflict);
        }
        if root.state.status != event_sink::EventSinkStatus::Active {
            return Err(SinkError::NotFound(format!("event sink '{name}'")));
        }
        let definition = self
            .checked(organisation, changes.apply_to(&root.state.definition))
            .await?;
        let events = EventSinkCommand::Configure {
            definition,
            by: by.to_string(),
            at: Utc::now(),
        }
        .handle(&root.state)
        .map_err(|e| named_error(e, name))?;
        self.commit(root, events, organisation, name).await?;
        self.current(organisation, name).await
    }

    pub async fn delete(&self, organisation: &str, name: &str, by: &str) -> Result<(), SinkError> {
        event_sink::validate_name(name).map_err(domain_error)?;
        let root = self.load(organisation, name).await?;
        let events = EventSinkCommand::Delete {
            by: by.to_string(),
            at: Utc::now(),
        }
        .handle(&root.state)
        .map_err(|e| named_error(e, name))?;
        self.commit(root, events, organisation, name).await
    }

    pub async fn get(
        &self,
        organisation: &str,
        name: &str,
    ) -> Result<Option<EventSinkRecord>, SinkError> {
        Ok(projection::get(&self.db, organisation, name).await?)
    }

    pub async fn get_by_id(
        &self,
        organisation: &str,
        id: Uuid,
    ) -> Result<Option<EventSinkRecord>, SinkError> {
        Ok(projection::get_by_id(&self.db, organisation, id).await?)
    }

    /// `None` lists every organisation's sinks; callers must have checked the
    /// caller may see them all.
    pub async fn list(
        &self,
        organisation: Option<&str>,
        matching: Option<Matching<'_>>,
    ) -> Result<Vec<EventSinkRecord>, SinkError> {
        let sinks = projection::list(&self.db, organisation).await?;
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

fn domain_error(e: EventSinkError) -> SinkError {
    match e {
        EventSinkError::NotFound => SinkError::NotFound("event sink".into()),
        EventSinkError::AlreadyExists => SinkError::AlreadyExists(e.to_string()),
        EventSinkError::Invalid(m) => SinkError::Invalid(m),
    }
}

fn named_error(e: EventSinkError, name: &str) -> SinkError {
    match e {
        EventSinkError::NotFound => SinkError::NotFound(format!("event sink '{name}'")),
        EventSinkError::AlreadyExists => SinkError::AlreadyExists(format!(
            "event sink '{name}' already exists with another definition; update or import it"
        )),
        EventSinkError::Invalid(m) => SinkError::Invalid(m),
    }
}

async fn ensure_organisation(db: &PgPool, organisation: &str) -> Result<(), SinkError> {
    let exists = sqlx::query_scalar!(
        r#"SELECT EXISTS (SELECT 1 FROM organisations WHERE name = $1) AS "exists!""#,
        organisation
    )
    .fetch_one(db)
    .await
    .map_err(|e| SinkError::Internal(anyhow::Error::new(e).context("check organisation")))?;
    if exists {
        Ok(())
    } else {
        Err(SinkError::NotFound(format!("organisation {organisation}")))
    }
}
