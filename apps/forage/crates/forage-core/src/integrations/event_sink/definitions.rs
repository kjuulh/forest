use std::sync::Mutex;

use super::{EventFilters, IntegrationEventRecord};
use crate::integrations::{Integration, IntegrationConfig};
use crate::platform::PlatformError;

/// `id` is the key Forage's delivery rows use.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EventSink {
    pub id: String,
    pub organisation: String,
    pub name: String,
    pub sink: String,
    pub credential: Option<String>,
    pub filters: EventFilters,
    pub mapping: String,
    pub enabled: bool,
    pub revision: i64,
    pub created_by: String,
    pub created_at: String,
    pub updated_at: String,
    pub updated_by: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EventSinkInput {
    pub sink: String,
    pub credential: Option<String>,
    pub filters: EventFilters,
    pub mapping: String,
    pub enabled: bool,
}

impl EventSink {
    pub fn input(&self) -> EventSinkInput {
        EventSinkInput {
            sink: self.sink.clone(),
            credential: self.credential.clone(),
            filters: self.filters.clone(),
            mapping: self.mapping.clone(),
            enabled: self.enabled,
        }
    }
}

/// Forest's EventSinkService. Every call carries a bearer token: a user's for
/// the UI, which Forest authorises (members read, admins write), or Forest's
/// service account for delivery and the one-time import.
#[async_trait::async_trait]
pub trait ForestEventSinks: Send + Sync {
    async fn list_event_sinks(
        &self,
        token: &str,
        organisation: &str,
    ) -> Result<Vec<EventSink>, PlatformError>;

    /// Service account only: every organisation's sinks.
    async fn list_all_event_sinks(&self, token: &str) -> Result<Vec<EventSink>, PlatformError>;

    /// Enabled sinks whose filters match the event, decided by Forest.
    async fn matching_event_sinks(
        &self,
        token: &str,
        event: &IntegrationEventRecord,
    ) -> Result<Vec<EventSink>, PlatformError>;

    /// `Ok(None)` when the organisation has no sink with this id.
    async fn get_event_sink(
        &self,
        token: &str,
        organisation: &str,
        id: &str,
    ) -> Result<Option<EventSink>, PlatformError>;

    async fn create_event_sink(
        &self,
        token: &str,
        organisation: &str,
        name: &str,
        input: EventSinkInput,
    ) -> Result<EventSink, PlatformError>;

    /// Replaces the whole definition. A stale `expected_revision` fails with
    /// `InvalidArgument`.
    async fn update_event_sink(
        &self,
        token: &str,
        organisation: &str,
        name: &str,
        input: EventSinkInput,
        expected_revision: Option<i64>,
    ) -> Result<EventSink, PlatformError>;

    async fn delete_event_sink(
        &self,
        token: &str,
        organisation: &str,
        name: &str,
    ) -> Result<(), PlatformError>;

    /// Service account only. Returns false when Forest already had this id
    /// for the name, including when the sink was deleted since.
    async fn import_event_sink(&self, token: &str, sink: &EventSink)
    -> Result<bool, PlatformError>;
}

/// The Forest sink a stored `event_sink` integration becomes, keeping its id
/// so its delivery history stays attached.
pub fn from_integration(integration: &Integration) -> Option<EventSink> {
    let IntegrationConfig::EventSink {
        sink,
        mapping,
        filters,
        credential,
    } = &integration.config
    else {
        return None;
    };
    Some(EventSink {
        id: integration.id.clone(),
        organisation: integration.organisation.clone(),
        name: integration.name.clone(),
        sink: sink.clone(),
        credential: credential.clone().filter(|c| !c.trim().is_empty()),
        filters: filters.clone(),
        mapping: mapping.clone(),
        enabled: integration.enabled,
        revision: 0,
        created_by: integration.created_by.clone(),
        created_at: integration.created_at.clone(),
        updated_at: integration.updated_at.clone(),
        updated_by: integration.created_by.clone(),
    })
}

fn list_matches(list: &[String], value: &str, globs: bool) -> bool {
    list.is_empty()
        || list.iter().any(|want| match want.strip_suffix('*') {
            Some(prefix) if globs && prefix.ends_with('.') => value.starts_with(prefix),
            _ => want == value,
        })
}

/// A test double with Forest's semantics: ids are fixed on create, imports
/// keep theirs, writes compile the mapping and, once any secret is added,
/// check the credential against them. `refuse_writes` stands in for a caller
/// who is not an admin.
#[derive(Default)]
pub struct InMemoryEventSinks {
    sinks: Mutex<Vec<EventSink>>,
    imported: Mutex<Vec<String>>,
    secrets: Vec<(String, String)>,
    pub refuse_writes: bool,
}

impl InMemoryEventSinks {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn with_secret(mut self, organisation: &str, name: &str) -> Self {
        self.secrets.push((organisation.into(), name.into()));
        self
    }

    pub fn refusing_writes(mut self) -> Self {
        self.refuse_writes = true;
        self
    }

    fn validate(&self, organisation: &str, input: &EventSinkInput) -> Result<(), PlatformError> {
        super::mapping::compile(&input.mapping).map_err(|e| {
            PlatformError::InvalidArgument(format!("the mapping does not compile: {e}"))
        })?;
        if let Some(credential) = &input.credential
            && !self.secrets.is_empty()
            && !self
                .secrets
                .iter()
                .any(|(o, n)| o == organisation && n == credential)
        {
            return Err(PlatformError::InvalidArgument(format!(
                "the credential '{credential}' is not a secret of organisation {organisation}"
            )));
        }
        Ok(())
    }

    pub fn with(self, sink: EventSink) -> Self {
        self.sinks.lock().expect("sinks").push(sink);
        self
    }

    pub fn all(&self) -> Vec<EventSink> {
        self.sinks.lock().expect("sinks").clone()
    }

    pub fn imported_ids(&self) -> Vec<String> {
        self.imported.lock().expect("imported").clone()
    }

    fn refuse(&self) -> Result<(), PlatformError> {
        if self.refuse_writes {
            Err(PlatformError::PermissionDenied(
                "admin access required".into(),
            ))
        } else {
            Ok(())
        }
    }
}

pub fn new_sink(organisation: &str, name: &str, id: &str, input: EventSinkInput) -> EventSink {
    EventSink {
        id: id.into(),
        organisation: organisation.into(),
        name: name.into(),
        sink: input.sink,
        credential: input.credential,
        filters: input.filters,
        mapping: input.mapping,
        enabled: input.enabled,
        revision: 1,
        created_by: "test".into(),
        created_at: "2026-12-03T12:00:00Z".into(),
        updated_at: "2026-12-03T12:00:00Z".into(),
        updated_by: "test".into(),
    }
}

#[async_trait::async_trait]
impl ForestEventSinks for InMemoryEventSinks {
    async fn list_event_sinks(
        &self,
        _token: &str,
        organisation: &str,
    ) -> Result<Vec<EventSink>, PlatformError> {
        Ok(self
            .all()
            .into_iter()
            .filter(|s| s.organisation == organisation)
            .collect())
    }

    async fn list_all_event_sinks(&self, _token: &str) -> Result<Vec<EventSink>, PlatformError> {
        Ok(self.all())
    }

    async fn matching_event_sinks(
        &self,
        _token: &str,
        event: &IntegrationEventRecord,
    ) -> Result<Vec<EventSink>, PlatformError> {
        let field = |k: &str| {
            event
                .payload
                .get(k)
                .and_then(serde_json::Value::as_str)
                .unwrap_or("")
                .to_string()
        };
        let (project, environment) = (field("project"), field("environment"));
        Ok(self
            .all()
            .into_iter()
            .filter(|s| {
                s.organisation == event.organisation
                    && s.enabled
                    && list_matches(&s.filters.projects, &project, false)
                    && list_matches(&s.filters.environments, &environment, false)
                    && list_matches(&s.filters.event_types, &event.event_type, true)
            })
            .collect())
    }

    async fn get_event_sink(
        &self,
        _token: &str,
        organisation: &str,
        id: &str,
    ) -> Result<Option<EventSink>, PlatformError> {
        Ok(self
            .all()
            .into_iter()
            .find(|s| s.organisation == organisation && s.id == id))
    }

    async fn create_event_sink(
        &self,
        _token: &str,
        organisation: &str,
        name: &str,
        input: EventSinkInput,
    ) -> Result<EventSink, PlatformError> {
        self.refuse()?;
        self.validate(organisation, &input)?;
        let mut sinks = self.sinks.lock().expect("sinks");
        if sinks
            .iter()
            .any(|s| s.organisation == organisation && s.name == name)
        {
            return Err(PlatformError::AlreadyExists(format!(
                "event sink '{name}' already exists"
            )));
        }
        let sink = new_sink(organisation, name, &uuid::Uuid::now_v7().to_string(), input);
        sinks.push(sink.clone());
        Ok(sink)
    }

    async fn update_event_sink(
        &self,
        _token: &str,
        organisation: &str,
        name: &str,
        input: EventSinkInput,
        expected_revision: Option<i64>,
    ) -> Result<EventSink, PlatformError> {
        self.refuse()?;
        self.validate(organisation, &input)?;
        let mut sinks = self.sinks.lock().expect("sinks");
        let sink = sinks
            .iter_mut()
            .find(|s| s.organisation == organisation && s.name == name)
            .ok_or_else(|| PlatformError::NotFound(format!("event sink '{name}'")))?;
        if expected_revision.is_some_and(|r| r != sink.revision) {
            return Err(PlatformError::InvalidArgument(
                "the event sink changed since it was read".into(),
            ));
        }
        if sink.input() != input {
            sink.sink = input.sink;
            sink.credential = input.credential;
            sink.filters = input.filters;
            sink.mapping = input.mapping;
            sink.enabled = input.enabled;
            sink.revision += 1;
        }
        Ok(sink.clone())
    }

    async fn delete_event_sink(
        &self,
        _token: &str,
        organisation: &str,
        name: &str,
    ) -> Result<(), PlatformError> {
        self.refuse()?;
        let mut sinks = self.sinks.lock().expect("sinks");
        let before = sinks.len();
        sinks.retain(|s| !(s.organisation == organisation && s.name == name));
        if sinks.len() == before {
            return Err(PlatformError::NotFound(format!("event sink '{name}'")));
        }
        Ok(())
    }

    async fn import_event_sink(
        &self,
        _token: &str,
        sink: &EventSink,
    ) -> Result<bool, PlatformError> {
        let mut imported = self.imported.lock().expect("imported");
        if imported.contains(&sink.id) {
            return Ok(false);
        }
        imported.push(sink.id.clone());
        self.sinks.lock().expect("sinks").push(sink.clone());
        Ok(true)
    }
}
