//! `terraform show -json` carries sensitive values in plaintext. Only the
//! output of [`reduce`] may be stored, shown or handed to a script, and it
//! carries attribute names, not values, except for the few in [`VALUES`].

use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

pub const SENSITIVE: &str = "(sensitive)";
pub const HIDDEN: &str = "(hidden)";
pub const KNOWN_AFTER_APPLY: &str = "(known after apply)";

/// The only attributes whose values leave [`reduce`], and only as scalars.
/// Everything else appears by name in [`PlanChange::changed`].
const VALUES: &[(&str, &[&str])] = &[
    ("aws_ecs_task_definition", &["family"]),
    ("aws_ecs_service", &["task_definition"]),
    ("aws_lambda_function", &["image_uri"]),
];

#[derive(Debug, thiserror::Error)]
pub enum PlanError {
    #[error("plan JSON has no `resource_changes` array where one was expected")]
    Malformed,
    #[error("a resource change has no valid actions")]
    MalformedActions,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Summary {
    pub create: u32,
    pub update: u32,
    pub replace: u32,
    pub delete: u32,
    /// Action sets this reduction does not recognise, such as `forget`.
    #[serde(default)]
    pub other: u32,
}

/// Only the image is carried by value: the rest of a container definition
/// holds plaintext environment values, so other fields appear by name only.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ContainerChange {
    pub name: String,
    pub image_before: Option<String>,
    pub image_after: Option<String>,
    pub other_changed: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PlanChange {
    pub address: String,
    #[serde(rename = "type")]
    pub resource_type: String,
    pub actions: Vec<String>,
    pub changed: Vec<String>,
    /// Values of this type's [`VALUES`] attributes, changed or not.
    pub before: Map<String, Value>,
    pub after: Map<String, Value>,
    /// `None` on a changed task definition means its containers did not
    /// parse, repeat a name, or are marked sensitive: the change is opaque.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub containers: Option<Vec<ContainerChange>>,
    /// On an ECS service: the task definition its configured
    /// `task_definition` expression refers to, when its only references are
    /// that task definition's `.arn` and the bare resource. Functions,
    /// conditions and literals around them are not visible in the plan.
    pub task_definition_ref: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Plan {
    pub summary: Summary,
    pub changes: Vec<PlanChange>,
    pub image_only: bool,
    /// Deleted outright, not replaced.
    pub has_destroy: bool,
}

impl Plan {
    /// One plan for a destination with several terraform roots. It is
    /// image-only when every root that changes something is: addresses can
    /// repeat across roots, so a service is never matched to another root's
    /// task definition.
    pub fn merge(plans: impl IntoIterator<Item = Plan>) -> Plan {
        let mut out = Plan::default();
        let mut image_only = true;
        for plan in plans {
            if !plan.changes.is_empty() {
                image_only &= plan.image_only;
            }
            out.summary.create += plan.summary.create;
            out.summary.update += plan.summary.update;
            out.summary.replace += plan.summary.replace;
            out.summary.delete += plan.summary.delete;
            out.summary.other += plan.summary.other;
            out.has_destroy |= plan.has_destroy;
            out.changes.extend(plan.changes);
        }
        out.image_only = image_only && !out.changes.is_empty();
        out
    }
}

pub fn reduce(show_json: &Value) -> Result<Plan, PlanError> {
    let changes = match show_json.get("resource_changes") {
        None => &[][..], // OpenTofu omits the field if no resources change.
        Some(Value::Array(changes)) => changes.as_slice(),
        Some(_) => return Err(PlanError::Malformed),
    };
    let refs = service_task_definition_refs(show_json.get("configuration"));
    let mut plan = Plan::default();
    for rc in changes {
        let change = rc.get("change").unwrap_or(&Value::Null);
        let actions: Vec<String> = change
            .get("actions")
            .and_then(Value::as_array)
            .filter(|actions| !actions.is_empty())
            .ok_or(PlanError::MalformedActions)?
            .iter()
            .map(|action| {
                action
                    .as_str()
                    .map(str::to_owned)
                    .ok_or(PlanError::MalformedActions)
            })
            .collect::<Result<_, _>>()?;
        match actions_kind(&actions) {
            ActionKind::Unchanged => continue,
            ActionKind::Create => plan.summary.create += 1,
            ActionKind::Update => plan.summary.update += 1,
            ActionKind::Replace => plan.summary.replace += 1,
            ActionKind::Delete => {
                plan.summary.delete += 1;
                plan.has_destroy = true;
            }
            ActionKind::Other => plan.summary.other += 1,
        }
        let mut reduced = reduce_change(rc, change, actions);
        if reduced.resource_type == "aws_ecs_service" {
            reduced.task_definition_ref = refs.get(&config_address(&reduced.address)).cloned();
        }
        plan.changes.push(reduced);
    }
    plan.image_only = image_only(&plan.changes);
    Ok(plan)
}

enum ActionKind {
    Unchanged,
    Create,
    Update,
    Replace,
    Delete,
    Other,
}

fn actions_kind(actions: &[String]) -> ActionKind {
    let actions: Vec<&str> = actions.iter().map(String::as_str).collect();
    match actions.as_slice() {
        ["no-op"] | ["read"] => ActionKind::Unchanged,
        ["create"] => ActionKind::Create,
        ["update"] => ActionKind::Update,
        ["delete"] => ActionKind::Delete,
        ["delete", "create"] | ["create", "delete"] => ActionKind::Replace,
        _ => ActionKind::Other,
    }
}

fn reduce_change(rc: &Value, change: &Value, actions: Vec<String>) -> PlanChange {
    let text = |v: Option<&Value>| v.and_then(Value::as_str).unwrap_or_default().to_string();
    let resource_type = text(rc.get("type"));
    let before = change.get("before").unwrap_or(&Value::Null);
    let after = change.get("after").unwrap_or(&Value::Null);
    let after_unknown = change.get("after_unknown").unwrap_or(&Value::Null);
    let before_sensitive = change.get("before_sensitive").unwrap_or(&Value::Null);
    let after_sensitive = change.get("after_sensitive").unwrap_or(&Value::Null);
    let field = |v: &Value, k: &str| v.get(k).cloned().unwrap_or(Value::Null);

    let keys: BTreeSet<&String> = [before, after, after_unknown]
        .into_iter()
        .filter_map(Value::as_object)
        .flat_map(Map::keys)
        .collect();
    let changed: Vec<String> = keys
        .into_iter()
        .filter(|k| {
            field(before, k) != field(after, k) || is_truthy_marker(&field(after_unknown, k))
        })
        .cloned()
        .collect();

    let mut out = PlanChange {
        address: text(rc.get("address")),
        resource_type: resource_type.clone(),
        actions,
        changed,
        before: Map::new(),
        after: Map::new(),
        containers: None,
        task_definition_ref: None,
    };
    for key in values_for(&resource_type) {
        if before.get(key).is_some() {
            out.before.insert(
                (*key).into(),
                scalar(
                    &field(before, key),
                    &field(before_sensitive, key),
                    &Value::Null,
                ),
            );
        }
        if after.get(key).is_some() || after_unknown.get(key).is_some() {
            out.after.insert(
                (*key).into(),
                scalar(
                    &field(after, key),
                    &field(after_sensitive, key),
                    &field(after_unknown, key),
                ),
            );
        }
    }
    if resource_type == "aws_ecs_task_definition"
        && out.changed.iter().any(|k| k == "container_definitions")
    {
        let key = "container_definitions";
        out.containers = container_changes(
            &field(before, key),
            &field(after, key),
            &field(before_sensitive, key),
            &field(after_sensitive, key),
            &field(after_unknown, key),
        );
    }
    out
}

/// `module.a["x"].module.b[0].aws_ecs_service.s[1]` → `module.a.module.b.aws_ecs_service.s`:
/// configuration addresses carry no instance keys.
fn config_address(address: &str) -> String {
    let mut out = String::with_capacity(address.len());
    let mut depth = 0usize;
    let mut quoted = false;
    for c in address.chars() {
        match c {
            '"' if depth > 0 => quoted = !quoted,
            '[' if !quoted => depth += 1,
            ']' if !quoted && depth > 0 => depth -= 1,
            _ if depth == 0 => out.push(c),
            _ => {}
        }
    }
    out
}

/// Service address → the task definition its `task_definition` expression
/// refers to, kept only when the expression's references are exactly
/// `aws_ecs_task_definition.<name>.arn` and the bare resource. References
/// do not show functions, conditions or literals around them, so this
/// trusts that the configuration itself was reviewed.
fn service_task_definition_refs(configuration: Option<&Value>) -> BTreeMap<String, String> {
    fn walk(module: &Value, prefix: &str, out: &mut BTreeMap<String, String>) {
        for resource in module
            .get("resources")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
        {
            if resource.get("type").and_then(Value::as_str) != Some("aws_ecs_service") {
                continue;
            }
            let Some(address) = resource.get("address").and_then(Value::as_str) else {
                continue;
            };
            let expression = &resource["expressions"]["task_definition"];
            if expression.get("constant_value").is_some() {
                continue;
            }
            let references: BTreeSet<&str> = expression
                .get("references")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
                .collect();
            let mut targets = references.iter().filter_map(|r| {
                let rest = r.strip_prefix("aws_ecs_task_definition.")?;
                Some(rest.strip_suffix(".arn").unwrap_or(rest))
            });
            let Some(target) = targets.next() else {
                continue;
            };
            let exact = !target.contains('.')
                && references.iter().all(|r| {
                    *r == format!("aws_ecs_task_definition.{target}.arn")
                        || *r == format!("aws_ecs_task_definition.{target}")
                })
                && references.contains(format!("aws_ecs_task_definition.{target}.arn").as_str());
            if exact {
                out.insert(
                    format!("{prefix}{address}"),
                    format!("{prefix}aws_ecs_task_definition.{target}"),
                );
            }
        }
        for (name, call) in module
            .get("module_calls")
            .and_then(Value::as_object)
            .into_iter()
            .flatten()
        {
            if let Some(child) = call.get("module") {
                walk(child, &format!("{prefix}module.{name}."), out);
            }
        }
    }
    let mut out = BTreeMap::new();
    if let Some(root) = configuration.and_then(|c| c.get("root_module")) {
        walk(root, "", &mut out);
    }
    out
}

fn values_for(resource_type: &str) -> &'static [&'static str] {
    VALUES
        .iter()
        .find(|(t, _)| *t == resource_type)
        .map_or(&[], |(_, keys)| keys)
}

fn is_truthy_marker(marker: &Value) -> bool {
    match marker {
        Value::Bool(b) => *b,
        Value::Array(items) => items.iter().any(is_truthy_marker),
        Value::Object(map) => map.values().any(is_truthy_marker),
        _ => false,
    }
}

/// Any sensitivity marker on the attribute, at any depth, hides it.
fn scalar(value: &Value, sensitive: &Value, unknown: &Value) -> Value {
    if is_truthy_marker(sensitive) {
        return Value::String(SENSITIVE.into());
    }
    if is_truthy_marker(unknown) {
        return Value::String(KNOWN_AFTER_APPLY.into());
    }
    match value {
        Value::String(_) | Value::Number(_) | Value::Bool(_) | Value::Null => value.clone(),
        _ => Value::String(HIDDEN.into()),
    }
}

fn container_changes(
    before: &Value,
    after: &Value,
    before_sensitive: &Value,
    after_sensitive: &Value,
    unknown: &Value,
) -> Option<Vec<ContainerChange>> {
    if is_truthy_marker(before_sensitive)
        || is_truthy_marker(after_sensitive)
        || is_truthy_marker(unknown)
    {
        return None;
    }
    let before = containers_by_name(before)?;
    let after = containers_by_name(after)?;
    let names: BTreeSet<&String> = before.keys().chain(after.keys()).collect();
    let mut out = Vec::new();
    for name in names {
        let b = before.get(name);
        let a = after.get(name);
        let image = |c: Option<&Map<String, Value>>| {
            c.and_then(|c| c.get("image"))
                .and_then(Value::as_str)
                .map(str::to_string)
        };
        let fields: BTreeSet<&String> = b.into_iter().chain(a).flat_map(Map::keys).collect();
        let other_changed = match (b, a) {
            (Some(b), Some(a)) => fields
                .into_iter()
                .filter(|f| f.as_str() != "image" && b.get(*f) != a.get(*f))
                .cloned()
                .collect(),
            _ => vec!["(container added or removed)".to_string()],
        };
        out.push(ContainerChange {
            name: name.clone(),
            image_before: image(b),
            image_after: image(a),
            other_changed,
        });
    }
    Some(out)
}

/// `None` when the definitions do not parse or repeat a container name.
fn containers_by_name(value: &Value) -> Option<BTreeMap<String, Map<String, Value>>> {
    let parsed: Value = match value {
        Value::String(s) => serde_json::from_str(s).ok()?,
        Value::Array(_) => value.clone(),
        _ => return None,
    };
    let mut out = BTreeMap::new();
    for c in parsed.as_array()? {
        let c = c.as_object()?;
        let name = c.get("name")?.as_str()?.to_string();
        if out.insert(name, c.clone()).is_some() {
            return None;
        }
    }
    Some(out)
}

fn computed(resource_type: &str) -> &'static [&'static str] {
    match resource_type {
        "aws_ecs_task_definition" => &["arn", "arn_without_revision", "id", "revision"],
        "aws_lambda_function" => &[
            "code_sha256",
            "last_modified",
            "qualified_arn",
            "qualified_invoke_arn",
            "source_code_hash",
            "source_code_size",
            "version",
        ],
        _ => &[],
    }
}

fn only_changed(change: &PlanChange, allowed: &[&str]) -> bool {
    let computed = computed(&change.resource_type);
    change
        .changed
        .iter()
        .all(|k| allowed.contains(&k.as_str()) || computed.contains(&k.as_str()))
}

fn known_string<'a>(values: &'a Map<String, Value>, key: &str) -> Option<&'a str> {
    values
        .get(key)
        .and_then(Value::as_str)
        .filter(|v| ![SENSITIVE, HIDDEN, KNOWN_AFTER_APPLY].contains(v))
}

/// `arn:aws:ecs:<region>:<account>:task-definition/<family>:<revision>` or
/// `<family>:<revision>`.
fn task_definition_family(reference: &str) -> Option<&str> {
    let tail = reference
        .rsplit_once("task-definition/")
        .map_or(reference, |(_, tail)| tail);
    let (family, revision) = tail.rsplit_once(':')?;
    (!family.is_empty() && revision.chars().all(|c| c.is_ascii_digit())).then_some(family)
}

fn task_def_moves_only_images(change: &PlanChange) -> bool {
    let actions: Vec<&str> = change.actions.iter().map(String::as_str).collect();
    let replace_or_update = matches!(
        actions.as_slice(),
        ["update"] | ["delete", "create"] | ["create", "delete"]
    );
    let images_only = change.containers.as_ref().is_some_and(|cs| {
        !cs.is_empty()
            && cs.iter().all(|c| {
                c.other_changed.is_empty() && c.image_before.is_some() && c.image_after.is_some()
            })
            && cs.iter().any(|c| c.image_before != c.image_after)
    });
    replace_or_update
        && change.changed.iter().any(|k| k == "container_definitions")
        && only_changed(change, &["container_definitions"])
        && images_only
}

/// Strict: every change moves an image and nothing else. An ECS task
/// definition whose containers differ only in image; an ECS service whose
/// only change is `task_definition`, becoming known after apply, from a
/// revision of a family whose task definition in this plan moved only
/// images, and whose configured expression references only that task
/// definition's `.arn` (this trusts the configuration: see the decision
/// record); a Lambda function whose only change is `image_uri`. Any create,
/// delete, unrecognised action, other attribute or resource type, or an
/// empty plan, is not image-only.
fn image_only(changes: &[PlanChange]) -> bool {
    if changes.is_empty() {
        return false;
    }
    let moved_families: BTreeSet<&str> = changes
        .iter()
        .filter(|c| c.resource_type == "aws_ecs_task_definition" && task_def_moves_only_images(c))
        .filter_map(|c| {
            let before = known_string(&c.before, "family");
            let after = known_string(&c.after, "family");
            (before == after).then_some(before).flatten()
        })
        .collect();
    let moved_task_defs: BTreeMap<String, &str> = changes
        .iter()
        .filter(|c| c.resource_type == "aws_ecs_task_definition" && task_def_moves_only_images(c))
        .filter_map(|c| {
            Some((
                config_address(&c.address),
                known_string(&c.after, "family")?,
            ))
        })
        .collect();
    changes
        .iter()
        .all(|change| match change.resource_type.as_str() {
            "aws_ecs_task_definition" => {
                task_def_moves_only_images(change)
                    && known_string(&change.after, "family")
                        .is_some_and(|f| moved_families.contains(f))
            }
            "aws_ecs_service" => {
                change.actions == ["update"]
                    && only_changed(change, &["task_definition"])
                    && change.after.get("task_definition")
                        == Some(&Value::String(KNOWN_AFTER_APPLY.into()))
                    && known_string(&change.before, "task_definition")
                        .and_then(task_definition_family)
                        .zip(change.task_definition_ref.as_ref())
                        .is_some_and(|(family, target)| {
                            moved_families.contains(family)
                                && moved_task_defs.get(target) == Some(&family)
                        })
            }
            "aws_lambda_function" => {
                change.actions == ["update"]
                    && change.changed.iter().any(|k| k == "image_uri")
                    && only_changed(change, &["image_uri"])
            }
            _ => false,
        })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    const SECRET: &str = "hunter2-do-not-leak";

    fn show(changes: Value) -> Value {
        json!({ "format_version": "1.2", "resource_changes": changes })
    }

    fn task_def_arn_refs(target: &str) -> Value {
        json!([
            format!("aws_ecs_task_definition.{target}.arn"),
            format!("aws_ecs_task_definition.{target}")
        ])
    }

    fn with_service_config(mut plan: Value, services: &[(&str, Value)]) -> Value {
        let resources: Vec<Value> = services
            .iter()
            .map(|(name, references)| {
                json!({
                    "address": format!("aws_ecs_service.{name}"), "type": "aws_ecs_service",
                    "expressions": {"task_definition": {"references": references}}
                })
            })
            .collect();
        plan["configuration"] = json!({"root_module": {"resources": resources}});
        plan
    }

    fn moved(family: &str) -> Value {
        task_def(
            family,
            json!([{"name": "app", "image": "img:1"}]),
            json!([{"name": "app", "image": "img:2"}]),
        )
    }

    fn update(address: &str, resource_type: &str, before: Value, after: Value) -> Value {
        json!({
            "address": address, "type": resource_type,
            "change": {"actions": ["update"], "before": before, "after": after, "after_unknown": {}}
        })
    }

    fn defs(containers: Value) -> String {
        containers.to_string()
    }

    fn task_def(family: &str, before: Value, after: Value) -> Value {
        json!({
            "address": format!("aws_ecs_task_definition.{family}"), "type": "aws_ecs_task_definition",
            "change": {
                "actions": ["delete", "create"],
                "before": {"family": family, "container_definitions": defs(before), "arn": "a"},
                "after": {"family": family, "container_definitions": defs(after)},
                "after_unknown": {"arn": true, "revision": true}
            }
        })
    }

    fn service(name: &str, from: &str) -> Value {
        json!({
            "address": format!("aws_ecs_service.{name}"), "type": "aws_ecs_service",
            "change": {
                "actions": ["update"],
                "before": {"task_definition": from, "desired_count": 1},
                "after": {"desired_count": 1},
                "after_unknown": {"task_definition": true}
            }
        })
    }

    fn arn(family: &str, revision: u32) -> String {
        format!("arn:aws:ecs:eu-west-1:1:task-definition/{family}:{revision}")
    }

    #[test]
    fn no_value_outside_the_allowlist_reaches_the_reduced_plan() {
        let plan = reduce(&show(json!([
            update("aws_db_instance.a", "aws_db_instance",
                json!({"master_password_x": SECRET, "tags": {"k": SECRET}, "port": 5432}),
                json!({"master_password_x": "x", "tags": {"k": "v"}, "port": 5433})),
            update("aws_amplify_app.a", "aws_amplify_app",
                json!({"environment_variables": {"DB_URL": SECRET}}), json!({"environment_variables": {}})),
            update("aws_sagemaker_model.m", "aws_sagemaker_model",
                json!({"primary_container": [{"environment": {"K": SECRET}}]}), json!({"primary_container": []})),
            update("aws_batch_job_definition.b", "aws_batch_job_definition",
                json!({"container_properties": json!({"environment": [{"value": SECRET}]}).to_string()}),
                json!({"container_properties": "{}"})),
            update("aws_glue_job.g", "aws_glue_job",
                json!({"default_arguments": {"--api_key": SECRET}}), json!({"default_arguments": {}})),
            update("aws_ssm_parameter.p", "aws_ssm_parameter",
                json!({"insecure_value": SECRET}), json!({"insecure_value": "y"}))
        ])))
        .unwrap();
        let text = serde_json::to_string(&plan).unwrap();
        assert!(!text.contains(SECRET), "{text}");
        assert_eq!(
            plan.changes[0].changed,
            ["master_password_x", "port", "tags"]
        );
        assert!(
            plan.changes
                .iter()
                .all(|c| c.before.is_empty() && c.after.is_empty())
        );
    }

    #[test]
    fn an_allowlisted_value_under_any_sensitivity_marker_is_replaced() {
        let plan = reduce(&show(json!([{
            "address": "aws_lambda_function.f", "type": "aws_lambda_function",
            "change": {
                "actions": ["update"],
                "before": {"image_uri": SECRET}, "after": {"image_uri": "repo:2"},
                "before_sensitive": {"image_uri": [true]}, "after_sensitive": {}
            }
        }])))
        .unwrap();
        assert_eq!(plan.changes[0].before["image_uri"], json!(SENSITIVE));
        assert_eq!(plan.changes[0].after["image_uri"], json!("repo:2"));
    }

    #[test]
    fn container_environment_values_never_reach_the_reduced_plan() {
        let plan = reduce(&show(json!([task_def(
            "app",
            json!([{"name": "app", "image": "img:1", "environment": [{"name": "K", "value": SECRET}]}]),
            json!([{"name": "app", "image": "img:2", "environment": [{"name": "K", "value": "second-value-xyz"}]}]),
        )])))
        .unwrap();
        let text = serde_json::to_string(&plan).unwrap();
        assert!(
            !text.contains(SECRET) && !text.contains("second-value-xyz"),
            "{text}"
        );
        let c = &plan.changes[0].containers.as_ref().unwrap()[0];
        assert_eq!(c.other_changed, ["environment"]);
        assert!(!plan.image_only);
    }

    #[test]
    fn a_task_def_image_move_with_its_service_is_image_only() {
        let plan = reduce(&with_service_config(
            show(json!([moved("app"), service("app", &arn("app", 3))])),
            &[("app", task_def_arn_refs("app"))],
        ))
        .unwrap();
        assert!(plan.image_only);
    }

    #[test]
    fn a_service_without_configuration_is_not_image_only() {
        let plan = reduce(&show(json!([moved("app"), service("app", &arn("app", 3))]))).unwrap();
        assert!(!plan.image_only);
    }

    #[test]
    fn a_service_whose_expression_is_more_than_the_reference_is_not_image_only() {
        let conditional = json!([
            "aws_ecs_task_definition.app.revision",
            "aws_ecs_task_definition.app"
        ]);
        let plan = reduce(&with_service_config(
            show(json!([moved("app"), service("app", &arn("app", 3))])),
            &[("app", conditional)],
        ))
        .unwrap();
        assert!(!plan.image_only);
    }

    #[test]
    fn a_service_rewired_to_another_moved_task_def_is_not_image_only() {
        let plan = reduce(&with_service_config(
            show(json!([
                moved("app"),
                moved("admin"),
                service("app", &arn("app", 3))
            ])),
            &[("app", task_def_arn_refs("admin"))],
        ))
        .unwrap();
        assert!(!plan.image_only);
    }

    #[test]
    fn module_instance_keys_are_matched_to_configuration_addresses() {
        assert_eq!(
            config_address(r#"module.svc["a[0]"].module.x[0].aws_ecs_service.s[1]"#),
            "module.svc.module.x.aws_ecs_service.s"
        );
    }

    #[test]
    fn a_service_switching_to_another_family_is_not_image_only() {
        let plan = reduce(&show(json!([
            task_def(
                "app",
                json!([{"name": "app", "image": "img:1"}]),
                json!([{"name": "app", "image": "img:2"}])
            ),
            service("admin", &arn("admin", 3)),
        ])))
        .unwrap();
        assert!(!plan.image_only);
    }

    #[test]
    fn a_service_pointed_at_a_known_revision_is_not_image_only() {
        let mut svc = service("app", &arn("app", 3));
        svc["change"]["after"]["task_definition"] = json!(arn("privileged-debug", 9));
        svc["change"]["after_unknown"] = json!({});
        let plan = reduce(&show(json!([
            task_def(
                "app",
                json!([{"name": "app", "image": "img:1"}]),
                json!([{"name": "app", "image": "img:2"}])
            ),
            svc,
        ])))
        .unwrap();
        assert!(!plan.image_only);
    }

    #[test]
    fn repeated_container_names_make_the_change_opaque() {
        let plan = reduce(&show(json!([task_def(
            "app",
            json!([{"name": "app", "image": "img:1"}]),
            json!([{"name": "app", "image": "img:2", "privileged": true}, {"name": "app", "image": "img:2"}]),
        )])))
        .unwrap();
        assert!(plan.changes[0].containers.is_none());
        assert!(!plan.image_only);
    }

    #[test]
    fn unknown_after_apply_is_marked_not_guessed() {
        let plan = reduce(&show(json!([service("app", &arn("app", 1))]))).unwrap();
        assert_eq!(
            plan.changes[0].after["task_definition"],
            json!(KNOWN_AFTER_APPLY)
        );
        assert!(!plan.image_only, "a service alone moves no image");
    }

    #[test]
    fn only_no_op_and_read_are_dropped() {
        let plan = reduce(&show(json!([
            {"address": "a.a", "type": "a", "change": {"actions": ["no-op"], "before": {"x": 1}, "after": {"x": 1}}},
            {"address": "b.b", "type": "b", "change": {"actions": ["read"], "before": null, "after": {"x": 1}}},
            {"address": "c.c", "type": "c", "change": {"actions": ["delete"], "before": {"x": 1}, "after": null}},
            {"address": "d.d", "type": "aws_lambda_function", "change": {"actions": ["forget"], "before": {"image_uri": "x"}, "after": null}}
        ])))
        .unwrap();
        assert_eq!(plan.changes.len(), 2);
        assert_eq!((plan.summary.delete, plan.summary.other), (1, 1));
        assert!(plan.has_destroy);
        assert!(!plan.image_only);
    }

    #[test]
    fn a_merged_plan_is_image_only_only_when_every_changing_root_is() {
        let whole = || {
            reduce(&with_service_config(
                show(json!([moved("app"), service("app", &arn("app", 3))])),
                &[("app", task_def_arn_refs("app"))],
            ))
            .unwrap()
        };
        let empty = reduce(&show(json!([]))).unwrap();
        assert!(Plan::merge([whole(), empty.clone(), whole()]).image_only);

        let service_alone = reduce(&with_service_config(
            show(json!([service("app", &arn("app", 3))])),
            &[("app", task_def_arn_refs("app"))],
        ))
        .unwrap();
        let task_def_alone = reduce(&show(json!([moved("app")]))).unwrap();
        let split = Plan::merge([service_alone, task_def_alone]);
        assert!(
            !split.image_only,
            "a service never matches another root's task definition"
        );
        assert_eq!(split.summary.update + split.summary.replace, 2);
        assert!(!Plan::merge([empty]).image_only);
    }

    #[test]
    fn invalid_actions_are_not_silently_removed_from_policy_evidence() {
        for actions in [json!(["update", null]), json!([]), json!(null)] {
            assert!(matches!(
                reduce(&json!({"resource_changes": [{"change": {"actions": actions}}]})),
                Err(PlanError::MalformedActions)
            ));
        }
        assert!(matches!(
            reduce(&json!({"resource_changes": null})),
            Err(PlanError::Malformed)
        ));
    }

    #[test]
    fn a_plan_without_resource_changes_is_empty_and_not_image_only() {
        let plan = reduce(&json!({"format_version": "1.2"})).unwrap();
        assert!(plan.changes.is_empty());
        assert!(!plan.image_only);
    }
}
