use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use uuid::Uuid;

use crate::services::change_evidence::{ChangeEvidence, ChangeKind, ChangedResource};

pub const SCHEMA_V1: &str = "forest.integration_event.v1";

/// What one release's deploy changed and the integration event it produced.
/// A stream holds at most a few evidence records and one outcome, so it has
/// no snapshot. Evidence carries attribute names only, never values.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, mire::EventData)]
#[serde(tag = "type", rename_all = "snake_case")]
#[mire(entity = "forest-release-integration")]
pub enum ReleaseIntegrationEvent {
    EvidenceRecorded {
        kind: ChangeKind,
        resources: Vec<ChangedResource>,
        recorded_at: DateTime<Utc>,
    },
    DeploymentRecorded {
        event_id: Uuid,
        event_type: String,
        payload: Value,
        occurred_at: DateTime<Utc>,
    },
}

#[derive(Debug, Default)]
pub struct ReleaseIntegration {
    pub evidence: Option<ChangeEvidence>,
    pub recorded_event: Option<String>,
}

impl mire::Aggregate for ReleaseIntegration {
    type Event = ReleaseIntegrationEvent;

    fn stream_category() -> &'static str {
        "forest-release-integration"
    }

    fn apply(&mut self, event: &ReleaseIntegrationEvent) {
        match event {
            ReleaseIntegrationEvent::EvidenceRecorded {
                kind, resources, ..
            } => {
                self.evidence = Some(ChangeEvidence {
                    kind: *kind,
                    resources: resources.clone(),
                })
            }
            ReleaseIntegrationEvent::DeploymentRecorded { event_type, .. } => {
                self.recorded_event = Some(event_type.clone())
            }
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Outcome {
    Succeeded,
    Failed,
}

impl Outcome {
    pub fn event_type(self) -> &'static str {
        match self {
            Self::Succeeded => "deployment.succeeded",
            Self::Failed => "deployment.failed",
        }
    }
}

#[derive(Debug, Clone)]
pub struct ReleaseContext {
    pub release_id: Uuid,
    pub intent_id: Uuid,
    pub artifact_id: Uuid,
    pub deploy_mode: bool,
    pub outcome: Outcome,
    pub organisation: String,
    pub project: String,
    pub environment: String,
    pub destination_name: String,
    pub destination_type: String,
    pub slug: Option<String>,
    pub started_at: Option<DateTime<Utc>>,
    pub completed_at: DateTime<Utc>,
    pub error: Option<String>,
    pub reference: Value,
    pub source: Value,
}

pub enum ReleaseIntegrationCommand {
    RecordEvidence {
        evidence: ChangeEvidence,
        at: DateTime<Utc>,
    },
    RecordOutcome {
        context: Box<ReleaseContext>,
    },
}

impl mire::Command for ReleaseIntegrationCommand {
    type Aggregate = ReleaseIntegration;
    type Error = std::convert::Infallible;
    type Events = Vec<ReleaseIntegrationEvent>;

    fn handle(self, state: &ReleaseIntegration) -> Result<Self::Events, Self::Error> {
        if state.recorded_event.is_some() {
            return Ok(vec![]);
        }
        match self {
            ReleaseIntegrationCommand::RecordEvidence { evidence, at } => {
                Ok(vec![ReleaseIntegrationEvent::EvidenceRecorded {
                    kind: evidence.kind,
                    resources: evidence.resources,
                    recorded_at: at,
                }])
            }
            ReleaseIntegrationCommand::RecordOutcome { context } => {
                let Some(evidence) = &state.evidence else {
                    return Ok(vec![]);
                };
                if evidence.kind != ChangeKind::Rollout || !context.deploy_mode {
                    return Ok(vec![]);
                }
                let event_type = context.outcome.event_type();
                let event_id = event_id(context.release_id, event_type);
                Ok(vec![ReleaseIntegrationEvent::DeploymentRecorded {
                    event_id,
                    event_type: event_type.to_string(),
                    payload: payload(event_id, &context, evidence),
                    occurred_at: context.completed_at,
                }])
            }
        }
    }
}

/// Deterministic, so a retried or rebuilt recording yields the same id.
pub fn event_id(release_id: Uuid, event_type: &str) -> Uuid {
    Uuid::new_v5(
        &Uuid::NAMESPACE_URL,
        format!("forest:integration-event:{release_id}:{event_type}").as_bytes(),
    )
}

pub fn payload(event_id: Uuid, c: &ReleaseContext, evidence: &ChangeEvidence) -> Value {
    let text = |v: &Value, key: &str| v.get(key).and_then(Value::as_str).map(str::to_string);
    let commit_sha = text(&c.reference, "commit_sha").unwrap_or_default();
    let version = text(&c.reference, "version")
        .filter(|v| !v.is_empty())
        .unwrap_or_else(|| commit_sha.clone());

    json!({
        "schema": SCHEMA_V1,
        "id": event_id,
        "type": c.outcome.event_type(),
        "occurred_at": c.completed_at.to_rfc3339(),
        "organisation": c.organisation,
        "project": c.project,
        "environment": c.environment,
        "destination": { "name": c.destination_name, "type": c.destination_type },
        "release": {
            "id": c.release_id,
            "intent_id": c.intent_id,
            "slug": c.slug,
            "artifact_id": c.artifact_id,
            "started_at": c.started_at.map(|t| t.to_rfc3339()),
            "completed_at": c.completed_at.to_rfc3339(),
        },
        "version": version,
        "revision": {
            "commit_sha": commit_sha,
            "branch": text(&c.reference, "commit_branch"),
            "repo_url": text(&c.reference, "repo_url"),
            "commit_message": text(&c.reference, "commit_message"),
        },
        "actor": {
            "username": text(&c.source, "username"),
            "source_type": text(&c.source, "source_type"),
            "run_url": text(&c.source, "run_url"),
        },
        "error": match c.outcome {
            Outcome::Failed => c.error.clone(),
            Outcome::Succeeded => None,
        },
        "changes": { "kind": evidence.kind.as_str(), "resources": evidence.resources },
    })
}

#[cfg(test)]
#[path = "release_integration_tests.rs"]
mod tests;
