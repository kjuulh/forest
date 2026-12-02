pub mod delivery;
pub mod delivery_domain;
pub mod mapping;
pub mod otlp;
pub mod secrets;

use std::collections::{BTreeMap, HashMap};

use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::{Integration, IntegrationConfig, IntegrationType};

pub const EVENT_SCHEMA_V1: &str = "forest.integration_event.v1";

pub const DURABLE_SUBSCRIPTION: &str = "forage-integrations";

pub const EVENT_RESOURCE_TYPE: &str = "integration_event";

pub const DASH0_TEMPLATE: &str = include_str!("dash0_template.rhai");

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct EventFilters {
    #[serde(default)]
    pub projects: Vec<String>,
    #[serde(default)]
    pub environments: Vec<String>,
    #[serde(default)]
    pub event_types: Vec<String>,
}

impl EventFilters {
    pub fn from_text(projects: &str, environments: &str, event_types: &str) -> Self {
        Self {
            projects: split_list(projects),
            environments: split_list(environments),
            event_types: split_list(event_types),
        }
    }

    pub fn projects_text(&self) -> String {
        self.projects.join(", ")
    }

    pub fn environments_text(&self) -> String {
        self.environments.join(", ")
    }

    pub fn event_types_text(&self) -> String {
        self.event_types.join(", ")
    }

    pub fn matches(&self, event: &Value) -> bool {
        let field = |k: &str| event.get(k).and_then(Value::as_str).unwrap_or("");
        list_matches(&self.projects, field("project"), false)
            && list_matches(&self.environments, field("environment"), false)
            && list_matches(&self.event_types, field("type"), true)
    }
}

fn split_list(s: &str) -> Vec<String> {
    s.split(',')
        .map(str::trim)
        .filter(|v| !v.is_empty())
        .map(String::from)
        .collect()
}

fn list_matches(list: &[String], value: &str, globs: bool) -> bool {
    list.is_empty()
        || list.iter().any(|want| match want.strip_suffix('*') {
            Some(prefix) if globs && prefix.ends_with('.') => value.starts_with(prefix),
            _ => want == value,
        })
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SinkKind {
    OtlpLogs,
}

impl SinkKind {
    pub fn label(&self) -> &'static str {
        match self {
            Self::OtlpLogs => "OTLP logs",
        }
    }

    pub fn default_template(&self) -> &'static str {
        match self {
            Self::OtlpLogs => DASH0_TEMPLATE,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AuthScheme {
    Bearer,
    Plain,
}

/// How a sink sends the integration's credential: `bearer` as
/// `<header>: Bearer <value>` (header defaults to Authorization), `plain` as
/// `<header>: <value>`, which needs a header.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SinkAuth {
    pub scheme: AuthScheme,
    #[serde(default)]
    pub header: Option<String>,
}

impl SinkAuth {
    pub fn header_name(&self) -> &str {
        self.header.as_deref().unwrap_or("Authorization")
    }

    pub fn header_value(&self, secret: &str) -> String {
        match self.scheme {
            AuthScheme::Bearer => format!("Bearer {secret}"),
            AuthScheme::Plain => secret.to_string(),
        }
    }
}

fn valid_header_name(name: &str) -> bool {
    !name.is_empty()
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"!#$%&'*+-.^_`|~".contains(&b))
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct SinkDefinition {
    pub name: String,
    pub kind: SinkKind,
    pub endpoint: String,
    #[serde(default)]
    pub headers: BTreeMap<String, String>,
    #[serde(default)]
    pub auth: Option<SinkAuth>,
    pub organisations: Vec<String>,
}

#[derive(Debug, Clone, Default)]
pub struct SinkRegistry {
    sinks: Vec<SinkDefinition>,
}

impl SinkRegistry {
    pub fn parse(json: &str) -> Result<Self, String> {
        let sinks: Vec<SinkDefinition> =
            serde_json::from_str(json).map_err(|e| format!("invalid sink list: {e}"))?;
        let mut seen = std::collections::HashSet::new();
        for sink in &sinks {
            if !seen.insert(sink.name.as_str()) {
                return Err(format!("sink '{}' is defined twice", sink.name));
            }
            super::validate_webhook_url(&sink.endpoint)
                .map_err(|_| format!("sink '{}' endpoint must use HTTPS", sink.name))?;
            if sink.organisations.is_empty() {
                return Err(format!("sink '{}' lists no organisations", sink.name));
            }
            if let Some(auth) = &sink.auth {
                if auth.scheme == AuthScheme::Plain && auth.header.is_none() {
                    return Err(format!(
                        "sink '{}' uses plain auth without a header",
                        sink.name
                    ));
                }
                if !valid_header_name(auth.header_name()) {
                    return Err(format!(
                        "sink '{}' has an invalid auth header name",
                        sink.name
                    ));
                }
            }
        }
        Ok(Self { sinks })
    }

    pub fn is_empty(&self) -> bool {
        self.sinks.is_empty()
    }

    pub fn for_org(&self, organisation: &str) -> Vec<&SinkDefinition> {
        self.sinks
            .iter()
            .filter(|s| s.organisations.iter().any(|o| o == organisation))
            .collect()
    }

    pub fn get(&self, organisation: &str, name: &str) -> Option<&SinkDefinition> {
        self.for_org(organisation)
            .into_iter()
            .find(|s| s.name == name)
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct IntegrationEventRecord {
    pub id: String,
    pub event_type: String,
    pub organisation: String,
    pub project: String,
    pub payload: Value,
}

impl IntegrationEventRecord {
    pub fn from_payload(payload: Value) -> Result<Self, String> {
        let field = |k: &str| {
            payload
                .get(k)
                .and_then(Value::as_str)
                .filter(|v| !v.is_empty())
                .map(String::from)
                .ok_or_else(|| format!("integration event has no '{k}'"))
        };
        Ok(Self {
            id: field("id")?,
            event_type: field("type")?,
            organisation: field("organisation")?,
            project: field("project").unwrap_or_default(),
            payload,
        })
    }

    /// `Ok(None)` for a schema this Forage does not understand: the caller
    /// acknowledges it rather than retrying forever.
    pub fn from_org_event_metadata(
        metadata: &HashMap<String, String>,
    ) -> Result<Option<Self>, String> {
        if metadata.get("schema").map(String::as_str) != Some(EVENT_SCHEMA_V1) {
            return Ok(None);
        }
        let raw = metadata
            .get("payload")
            .ok_or("integration event has no payload")?;
        let payload: Value =
            serde_json::from_str(raw).map_err(|e| format!("integration event payload: {e}"))?;
        Self::from_payload(payload).map(Some)
    }
}

pub fn matching_integrations(
    integrations: &[Integration],
    event: &IntegrationEventRecord,
) -> Vec<String> {
    integrations
        .iter()
        .filter(|i| {
            i.enabled
                && i.integration_type == IntegrationType::EventSink
                && i.organisation == event.organisation
        })
        .filter(|i| match &i.config {
            IntegrationConfig::EventSink { filters, .. } => filters.matches(&event.payload),
            _ => false,
        })
        .map(|i| i.id.clone())
        .collect()
}

#[async_trait::async_trait]
pub trait IntegrationEventSource: Send + Sync {
    async fn recent_events(
        &self,
        organisation: &str,
        limit: i32,
    ) -> Result<Vec<IntegrationEventRecord>, String>;
}

pub fn fixture_event(organisation: &str) -> IntegrationEventRecord {
    let payload = serde_json::json!({
        "schema": EVENT_SCHEMA_V1,
        "id": "00000000-0000-7000-8000-000000000000",
        "type": "deployment.succeeded",
        "occurred_at": "2026-12-02T10:39:33Z",
        "organisation": organisation,
        "project": "example-service",
        "environment": "dev",
        "destination": { "name": "dev/eu-west-1/ecs", "type": "forest/terraform@1" },
        "release": {
            "id": "00000000-0000-7000-8000-000000000001",
            "intent_id": "00000000-0000-7000-8000-000000000002",
            "slug": "example-release",
            "artifact_id": "00000000-0000-7000-8000-000000000003",
            "started_at": "2026-12-02T10:38:13Z",
            "completed_at": "2026-12-02T10:39:33Z"
        },
        "version": "main-1a2b3c4",
        "revision": {
            "commit_sha": "1a2b3c4d5e6f7a8b9c0d1e2f3a4b5c6d7e8f9a0b",
            "branch": "main",
            "repo_url": "https://github.com/example/example-service",
            "commit_message": "feat: example change"
        },
        "actor": { "username": "example" },
        "error": null,
        "changes": {
            "kind": "rollout",
            "resources": [{
                "address": "aws_ecs_service.service",
                "type": "aws_ecs_service",
                "actions": ["update"],
                "attributes": ["task_definition"]
            }]
        }
    });
    IntegrationEventRecord::from_payload(payload).expect("fixture is a valid event")
}

#[cfg(test)]
mod tests;
