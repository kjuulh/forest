use super::*;
use serde_json::json;

fn plan(resources: Vec<Value>) -> Value {
    json!({
        "format_version": "1.2",
        "planned_values": {},
        "configuration": {},
        "resource_changes": resources,
    })
}

fn resource(address: &str, actions: &[&str]) -> Value {
    json!({"address": address, "change": {"actions": actions}})
}

fn summary(plan: &Value) -> PublicPlanSummary {
    summarize_plan(plan, &[1; 32], &BTreeMap::new()).unwrap()
}

#[test]
fn import_only_changes_survive_and_imports_can_also_update() {
    let mut imported = resource("aws_example.imported", &["no-op"]);
    imported["change"]["importing"] = json!({"id": "secret-import-id"});
    let mut updated = resource("aws_example.updated", &["update"]);
    updated["change"]["importing"] = json!({"identity": {"key": "secret-identity"}});
    let result = summary(&plan(vec![imported, updated]));
    assert_eq!(result.counts().imported, 2);
    assert_eq!(result.counts().changed, 1);
    assert_eq!(result.changes()[0].action, PlanAction::Import);
    assert!(result.changes().iter().all(|change| change.importing));
    assert_eq!(result.changes()[1].action, PlanAction::Update);
}

#[test]
fn only_destructive_replacements_and_deletes_increase_the_destroy_total() {
    let result = summary(&plan(vec![
        resource("aws_example.first", &["delete", "create"]),
        resource("aws_example.second", &["create", "delete"]),
        resource("aws_example.new", &["create"]),
        resource("aws_example.changed", &["update"]),
        resource("aws_example.removed", &["delete"]),
        resource("aws_example.detached", &["forget"]),
        resource("aws_example.recreated", &["forget", "create"]),
    ]));
    assert_eq!(
        result.counts(),
        &PlanCounts {
            imported: 0,
            added: 4,
            changed: 1,
            destroyed: 3,
            replaced: 2,
            forgotten: 2,
            forgotten_and_created: 1,
        }
    );
    assert_eq!(result.changes()[0].action, PlanAction::Replace);
    assert_eq!(result.changes()[1].action, PlanAction::Replace);
    assert_eq!(result.changes()[5].action, PlanAction::Forget);
    assert_eq!(result.changes()[6].action, PlanAction::ForgetThenCreate);
}

#[test]
fn reads_and_unchanged_resources_do_not_claim_resource_mutations() {
    let result = summary(&plan(vec![
        resource("data.aws_example.read", &["read"]),
        resource("aws_example.unchanged", &["no-op"]),
    ]));
    assert_eq!(result.counts(), &PlanCounts::default());
    assert!(result.changes().is_empty());
    assert_eq!(result.omitted_changes(), 0);
}

#[test]
fn serialization_and_debug_never_include_plan_values_or_raw_identities() {
    let secret = "auth_sentinel-secret-credential";
    let mut value = resource(&format!("aws_example.{secret}[\"{secret}\"]"), &["update"]);
    value["change"]["before"] = json!({"token": secret});
    value["change"]["after"] = json!({"password": secret});
    value["change"]["after_sensitive"] = json!({"password": true});
    value["change"]["importing"] = json!({"id": secret});
    let mut input = plan(vec![value]);
    input["outputs"] = json!({"token": {"value": secret}});
    input["diagnostic"] = json!({"detail": secret});
    let result = summary(&input);
    let serialized = serde_json::to_string(&result).unwrap();
    let debug = format!("{result:?}");
    assert!(!serialized.contains(secret));
    assert!(!debug.contains(secret));
    assert_eq!(result.counts().changed, 1);
    assert_eq!(result.counts().imported, 1);
    assert!(result.changes()[0].address().starts_with("resource#"));
    assert_eq!(result.changes()[0].address().len(), "resource#".len() + 64);
}

#[test]
fn fingerprints_are_stable_within_a_tenant_and_distinct_between_tenant_keys() {
    let input = plan(vec![resource(
        "aws_example.private[\"customer\"]",
        &["delete"],
    )]);
    let first = summary(&input);
    assert_eq!(first, summary(&input));
    let other = summarize_plan(&input, &[2; 32], &BTreeMap::new()).unwrap();
    assert_ne!(first.changes()[0].address(), other.changes()[0].address());
}

#[test]
fn only_approved_bounded_static_labels_are_published() {
    let input = plan(vec![
        resource("aws_example.private[\"secret\"]", &["create"]),
        resource("aws_example.bad", &["create"]),
        resource("aws_example.long", &["create"]),
    ]);
    let labels = BTreeMap::from([
        (
            "aws_example.private[\"secret\"]".into(),
            "aws_example.public".into(),
        ),
        ("aws_example.bad".into(), "@everyone<script>".into()),
        ("aws_example.long".into(), "x".repeat(MAX_LABEL_BYTES + 1)),
    ]);
    let result = summarize_plan(&input, &[1; 32], &labels).unwrap();
    assert!(
        result.changes()[0]
            .address()
            .starts_with("aws_example.public#")
    );
    assert!(result.changes()[1].address().starts_with("resource#"));
    assert!(result.changes()[2].address().starts_with("resource#"));
    let encoded = serde_json::to_string(&result).unwrap();
    for private in ["secret", "@everyone", "<script>", &"x".repeat(129)] {
        assert!(!encoded.contains(private));
    }
}

#[test]
fn display_truncation_does_not_truncate_full_plan_counts() {
    let resources = (0..105)
        .map(|n| resource(&format!("aws_example.changed[{n}]"), &["update"]))
        .collect();
    let result = summary(&plan(resources));
    assert_eq!(result.counts().changed, 105);
    assert_eq!(result.changes().len(), MAX_CHANGES);
    assert_eq!(result.omitted_changes(), 5);
}

#[test]
fn maximum_display_labels_stay_within_the_publication_byte_budget() {
    let resources = (0..100)
        .map(|n| resource(&format!("aws_example.changed[{n}]"), &["update"]))
        .collect();
    let labels = (0..100)
        .map(|n| {
            (
                format!("aws_example.changed[{n}]"),
                "x".repeat(MAX_LABEL_BYTES),
            )
        })
        .collect();
    let result = summarize_plan(&plan(resources), &[1; 32], &labels).unwrap();
    let encoded = serde_json::to_string(&result).unwrap();
    assert!(encoded.len() <= 32 * 1024);
    assert_eq!(result.changes().len(), MAX_CHANGES);
}

#[test]
fn malformed_or_unknown_actions_fail_closed_instead_of_reporting_no_changes() {
    for actions in [
        json!([]),
        json!(["create", "forget"]),
        json!(["auth_secret"]),
        json!("create"),
    ] {
        let input = plan(vec![
            json!({"address": "x", "change": {"actions": actions}}),
        ]);
        let error = summarize_plan(&input, &[1; 32], &BTreeMap::new()).unwrap_err();
        assert!(matches!(
            error,
            SummaryError::InvalidPlan | SummaryError::UnsupportedAction
        ));
        assert!(!format!("{error:?} {error}").contains("auth_secret"));
    }
    let mut invalid_import = resource("x", &["read"]);
    invalid_import["change"]["importing"] = json!({"id": "secret"});
    assert_eq!(
        summarize_plan(&plan(vec![invalid_import]), &[1; 32], &BTreeMap::new()),
        Err(SummaryError::InvalidPlan)
    );
}

#[test]
fn missing_resource_arrays_are_empty_but_invalid_shapes_are_not() {
    assert_eq!(
        summary(&json!({"format_version": "1.2", "planned_values": {}, "configuration": {}}))
            .counts(),
        &PlanCounts::default()
    );
    for resources in [
        json!(null),
        json!({}),
        json!([{"change": {"actions": ["create"]}}]),
    ] {
        let input = json!({"format_version": "1.2", "planned_values": {}, "configuration": {}, "resource_changes": resources});
        assert_eq!(
            summarize_plan(&input, &[1; 32], &BTreeMap::new()),
            Err(SummaryError::InvalidPlan)
        );
    }
}

#[test]
fn failed_incomplete_deferred_and_state_documents_never_claim_complete_counts() {
    for failed in [
        json!({"errored": true}),
        json!({"complete": false}),
        json!({"deferred_changes": [{"reason": "unknown-provider"}]}),
    ] {
        for resources in [vec![], vec![resource("aws_example.partial", &["create"])]] {
            let mut input = plan(resources);
            input
                .as_object_mut()
                .unwrap()
                .extend(failed.as_object().unwrap().clone());
            assert_eq!(
                summarize_plan(&input, &[1; 32], &BTreeMap::new()),
                Err(SummaryError::UnsuccessfulPlan)
            );
        }
    }
    let state = json!({"format_version": "1.0", "values": {"root_module": {}}});
    assert_eq!(
        summarize_plan(&state, &[1; 32], &BTreeMap::new()),
        Err(SummaryError::InvalidPlan)
    );
}

#[test]
fn malformed_noops_and_empty_import_evidence_never_disappear_as_clean_plans() {
    for action in ["no-op", "read"] {
        let input = plan(vec![json!({"change": {"actions": [action]}})]);
        assert_eq!(
            summarize_plan(&input, &[1; 32], &BTreeMap::new()),
            Err(SummaryError::InvalidPlan)
        );
    }
    for evidence in [
        json!({}),
        json!({"id": ""}),
        json!({"identity": {}}),
        json!({"unknown": true}),
    ] {
        let mut item = resource("aws_example.bad", &["no-op"]);
        item["change"]["importing"] = evidence;
        assert_eq!(
            summarize_plan(&plan(vec![item]), &[1; 32], &BTreeMap::new()),
            Err(SummaryError::InvalidPlan)
        );
    }
}

#[test]
fn unknown_or_missing_plan_formats_never_publish_a_successful_empty_summary() {
    for input in [
        json!({}),
        json!({"format_version": "2.0"}),
        json!({"format_version": "1.secret"}),
    ] {
        assert_eq!(
            summarize_plan(&input, &[1; 32], &BTreeMap::new()),
            Err(SummaryError::UnsupportedFormat)
        );
    }
}
