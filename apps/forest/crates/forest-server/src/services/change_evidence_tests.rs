use serde_json::{Value, json};

use super::*;

fn plan(changes: Vec<Value>) -> Value {
    json!({ "format_version": "1.2", "resource_changes": changes })
}

fn change(address: &str, ty: &str, actions: &[&str], before: Value, after: Value) -> Value {
    json!({
        "address": address,
        "mode": "managed",
        "type": ty,
        "change": { "actions": actions, "before": before, "after": after, "after_unknown": {} }
    })
}

#[test]
fn a_new_task_definition_rolled_onto_the_service_is_a_rollout() {
    let evidence = classify(&[plan(vec![
        change(
            "module.svc.aws_ecs_task_definition.service",
            "aws_ecs_task_definition",
            &["delete", "create"],
            json!({"container_definitions": "old"}),
            json!({"container_definitions": "new"}),
        ),
        change(
            "module.svc.aws_ecs_service.service",
            "aws_ecs_service",
            &["update"],
            json!({"task_definition": "svc:1", "tags": {}}),
            json!({"task_definition": "svc:2", "tags": {}}),
        ),
    ])]);

    assert_eq!(evidence.kind, ChangeKind::Rollout);
    assert_eq!(evidence.resources[1].attributes, vec!["task_definition"]);
}

#[test]
fn an_unchanged_plan_is_no_change() {
    let evidence = classify(&[plan(vec![change(
        "aws_ecs_service.service",
        "aws_ecs_service",
        &["no-op"],
        json!({"task_definition": "svc:2"}),
        json!({"task_definition": "svc:2"}),
    )])]);

    assert_eq!(evidence.kind, ChangeKind::None);
    assert!(evidence.resources.is_empty());
}

#[test]
fn a_plan_without_resource_changes_is_no_change() {
    assert_eq!(
        classify(&[json!({"format_version": "1.2"})]).kind,
        ChangeKind::None
    );
}

#[test]
fn retagging_a_service_is_not_a_rollout_or_a_change() {
    let evidence = classify(&[plan(vec![change(
        "aws_ecs_service.service",
        "aws_ecs_service",
        &["update"],
        json!({"task_definition": "svc:2", "tags": {"a": "1"}, "tags_all": {"a": "1"}}),
        json!({"task_definition": "svc:2", "tags": {"a": "2"}, "tags_all": {"a": "2"}}),
    )])]);

    assert_eq!(evidence.kind, ChangeKind::None);
}

#[test]
fn a_table_change_alone_is_infrastructure_not_a_rollout() {
    let evidence = classify(&[plan(vec![change(
        "aws_dynamodb_table.t",
        "aws_dynamodb_table",
        &["update"],
        json!({"billing_mode": "PROVISIONED"}),
        json!({"billing_mode": "PAY_PER_REQUEST"}),
    )])]);

    assert_eq!(evidence.kind, ChangeKind::Infrastructure);
}

#[test]
fn deleting_a_service_is_infrastructure_not_a_rollout() {
    let evidence = classify(&[plan(vec![change(
        "aws_ecs_service.service",
        "aws_ecs_service",
        &["delete"],
        json!({"task_definition": "svc:2"}),
        Value::Null,
    )])]);

    assert_eq!(evidence.kind, ChangeKind::Infrastructure);
}

#[test]
fn data_sources_and_reads_are_ignored() {
    let evidence = classify(&[plan(vec![json!({
        "address": "data.aws_caller_identity.me",
        "mode": "data",
        "type": "aws_caller_identity",
        "change": { "actions": ["read"], "before": null, "after": {} }
    })])]);

    assert_eq!(evidence.kind, ChangeKind::None);
}

#[test]
fn an_attribute_known_only_after_apply_counts_as_changed() {
    let mut c = change(
        "aws_lambda_function.f",
        "aws_lambda_function",
        &["update"],
        json!({"source_code_hash": "a"}),
        json!({}),
    );
    c["change"]["after_unknown"] = json!({"source_code_hash": true});

    let evidence = classify(&[plan(vec![c])]);

    assert_eq!(evidence.kind, ChangeKind::Rollout);
    assert_eq!(evidence.resources[0].attributes, vec!["source_code_hash"]);
}

#[test]
fn values_never_leave_the_classifier() {
    let evidence = classify(&[plan(vec![change(
        "aws_ecs_task_definition.service",
        "aws_ecs_task_definition",
        &["create"],
        Value::Null,
        json!({"container_definitions": "SECRET_VALUE"}),
    )])]);

    let stored = serde_json::to_string(&evidence.resources).unwrap();
    assert!(!stored.contains("SECRET_VALUE"));
}

#[test]
fn rollouts_are_found_across_roots() {
    let infra = plan(vec![change(
        "aws_sqs_queue.q",
        "aws_sqs_queue",
        &["create"],
        Value::Null,
        json!({"name": "q"}),
    )]);
    let workload = plan(vec![change(
        "aws_ecs_service.service",
        "aws_ecs_service",
        &["create"],
        Value::Null,
        json!({"name": "svc"}),
    )]);

    assert_eq!(classify(&[infra, workload]).kind, ChangeKind::Rollout);
}
