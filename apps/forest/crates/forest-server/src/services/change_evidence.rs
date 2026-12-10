use serde::{Deserialize, Serialize};
use serde_json::Value;

const WORKLOAD_TYPES: &[&str] = &[
    "aws_ecs_service",
    "aws_ecs_task_definition",
    "aws_lambda_function",
    "kubernetes_deployment",
    "kubernetes_deployment_v1",
    "kubernetes_stateful_set",
    "kubernetes_stateful_set_v1",
    "kubernetes_daemonset",
    "kubernetes_daemon_set_v1",
    "helm_release",
];

const COSMETIC_ATTRIBUTES: &[&str] = &["tags", "tags_all"];

const MAX_RESOURCES: usize = 200;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ChangeKind {
    None,
    Infrastructure,
    Rollout,
}

impl ChangeKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::None => "none",
            Self::Infrastructure => "infrastructure",
            Self::Rollout => "rollout",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChangedResource {
    pub address: String,
    #[serde(rename = "type")]
    pub resource_type: String,
    pub actions: Vec<String>,
    pub attributes: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChangeEvidence {
    pub kind: ChangeKind,
    pub resources: Vec<ChangedResource>,
}

/// Classifies the plans (`terraform show -json` output, one per root) a
/// release is about to apply. Only attribute names are kept, never values:
/// plans carry secrets.
pub fn classify(plans: &[Value]) -> ChangeEvidence {
    let mut resources = Vec::new();
    for plan in plans {
        let Some(changes) = plan.get("resource_changes").and_then(Value::as_array) else {
            continue;
        };
        for change in changes {
            if let Some(resource) = changed_resource(change) {
                resources.push(resource);
            }
        }
    }

    let kind = if resources.iter().any(is_rollout) {
        ChangeKind::Rollout
    } else if resources.iter().any(|r| !is_cosmetic(r)) {
        ChangeKind::Infrastructure
    } else {
        ChangeKind::None
    };

    resources.truncate(MAX_RESOURCES);
    ChangeEvidence { kind, resources }
}

fn changed_resource(change: &Value) -> Option<ChangedResource> {
    if change.get("mode").and_then(Value::as_str) != Some("managed") {
        return None;
    }
    let detail = change.get("change")?;
    let actions: Vec<String> = detail
        .get("actions")?
        .as_array()?
        .iter()
        .filter_map(|a| a.as_str().map(str::to_string))
        .collect();
    if actions.iter().all(|a| a == "no-op" || a == "read") {
        return None;
    }

    Some(ChangedResource {
        address: change.get("address")?.as_str()?.to_string(),
        resource_type: change.get("type")?.as_str()?.to_string(),
        attributes: changed_attributes(detail),
        actions,
    })
}

fn changed_attributes(detail: &Value) -> Vec<String> {
    let empty = serde_json::Map::new();
    let as_map = |key: &str| detail.get(key).and_then(Value::as_object).unwrap_or(&empty);
    let (before, after, unknown) = (as_map("before"), as_map("after"), as_map("after_unknown"));

    let mut names: Vec<String> = before
        .keys()
        .chain(after.keys())
        .chain(unknown.keys())
        .filter(|k| {
            before.get(*k) != after.get(*k)
                || unknown.get(*k).is_some_and(|u| u != &Value::Bool(false))
        })
        .cloned()
        .collect();
    names.sort();
    names.dedup();
    names
}

fn is_cosmetic(resource: &ChangedResource) -> bool {
    resource.actions == ["update"]
        && resource
            .attributes
            .iter()
            .all(|a| COSMETIC_ATTRIBUTES.contains(&a.as_str()))
}

fn is_rollout(resource: &ChangedResource) -> bool {
    WORKLOAD_TYPES.contains(&resource.resource_type.as_str())
        && resource
            .actions
            .iter()
            .any(|a| a == "create" || a == "update")
        && !is_cosmetic(resource)
}

#[cfg(test)]
#[path = "change_evidence_tests.rs"]
mod tests;
