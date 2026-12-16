use serde_json::json;

use super::*;

fn project(changes: &[Value], blocks: &str) -> (PreviewDiff, String) {
    let display = format!(
        "DRIFT_SECRET\nOpenTofu will perform the following actions:\n\n{blocks}\nPlan: 1 to add.\nChanges to Outputs:\n  + private = OUTPUT_SECRET\nWarning: DIAGNOSTIC_SECRET\n"
    );
    let mut log = String::new();
    let diff = PreviewDiff::from_masked_plan(&display, &json!({"resource_changes":changes}), |s| {
        log.push_str(s)
    });
    let wire = serde_json::to_string(&diff).unwrap();
    assert!(!wire.contains("SECRET"));
    assert!(!log.contains("SECRET"));
    (PreviewDiff::read(&wire).unwrap(), log)
}

fn change(name: &str, action: &str) -> Value {
    json!({"address":format!("example.{name}"), "type":"example", "name":name, "change":{"actions":[action]}})
}

#[test]
fn full_addresses_stay_with_their_blocks_but_import_comments_and_diagnostics_do_not() {
    let mut update = change("name", "update");
    let address = r#"module.nested["parent"].example.name["key with spaces"]"#;
    update["address"] = json!(address);
    let create = "  + resource \"example\" \"empty\" {}\n";
    let block = "  ~ resource \"example\" \"name\" {\n      ~ label = \"old\" -> \"new\"\n      ~ hidden = (sensitive value)\n    }\n";
    let destroy = "  - resource \"example\" \"gone\" {}\n";
    let blocks = format!(
        "  # example.empty will be created\n{create}\n  # {address} will be updated in-place\n  # (imported from \"IMPORT_SECRET\")\n{block}\n  # example.gone will be destroyed\n{destroy}"
    );
    let (diff, log) = project(
        &[change("empty", "create"), update, change("gone", "delete")],
        &blocks,
    );
    assert_eq!(
        diff.text(),
        format!("  # example.empty\n{create}  # {address}\n{block}  # example.gone\n{destroy}")
    );
    assert_eq!(log, format!("{create}{block}{destroy}"));
    assert_eq!(diff.warnings(), 1);
    assert!(!diff.truncated() && !diff.incomplete());
}

#[test]
fn escaped_and_literal_keys_cannot_republish_known_sensitive_values() {
    for (address, secret) in [
        (r#"example.detached["KEY_SECRET"]"#, "KEY_SECRET"),
        (r#"example.detached["KEY\"QUOTED"]"#, "KEY\"QUOTED"),
        (r#"module.shared["$${KEY}"].example.detached"#, "${KEY}"),
        (
            r#"module.shared["first\nsecond"].example.detached"#,
            "first\nsecond",
        ),
    ] {
        let mut resource = change("detached", "forget");
        resource["address"] = json!(address);
        resource["change"]["before"] = json!({"key": secret});
        resource["change"]["before_sensitive"] = json!({"key": true});
        let (diff, _) = project(
            &[resource],
            &format!(
                "  # {address} will be removed from the OpenTofu state but will not be destroyed\n  . resource \"example\" \"detached\" {{}}\n"
            ),
        );
        assert!(!diff.incomplete());
        assert!(diff.text().contains("(sensitive address hidden)"));
        assert!(!diff.text().contains(address));
    }
}

#[test]
fn unrecognised_or_mismatched_actions_are_not_size_truncation() {
    let (diff, log) = project(
        &[change("gone", "delete")],
        "  # example.gone will be created\n  + resource \"example\" \"gone\" {}\n",
    );
    assert!(diff.incomplete() && !diff.truncated());
    assert!(log.is_empty() && diff.text().is_empty());
}

#[test]
fn sensitive_aliases_are_withheld_before_native_quoting_can_change_them() {
    for (secret, rendered) in [
        (
            "first\nHEREDOC_SECRET",
            "<<-EOT\n          first\n          HEREDOC_SECRET\n        EOT",
        ),
        (
            r#"{"key":"JSON_SECRET"}"#,
            "jsonencode({key = \"JSON_SECRET\"})",
        ),
        ("${IMPORT_SECRET}", "\"$${IMPORT_SECRET}\""),
    ] {
        let mut update = change("name", "update");
        update["change"]["before"] = json!({"input":[{"password":secret}], "computed":secret});
        update["change"]["before_sensitive"] = json!({"input":[{"password":true}]});
        if secret.contains("IMPORT") {
            update["change"]["before_sensitive"] = json!({});
            update["change"]["importing"] = json!({"id":secret});
        }
        let (diff, log) = project(
            &[update],
            &format!(
                "  # example.name will be updated in-place\n  ~ resource \"example\" \"name\" {{\n      ~ computed = {rendered}\n    }}\n"
            ),
        );
        assert!(diff.text().contains("sensitive attributes hidden"));
        assert!(diff.text().contains(&log));
    }
}

#[test]
fn deposed_and_current_instances_use_their_own_masks_in_display_order() {
    let mut old = change("gone", "delete");
    old["deposed"] = json!("d01");
    old["change"]["before"] = json!({"computed":"record/ID_SECRET"});
    old["change"]["before_sensitive"] = json!({});
    let mut current = change("gone", "delete");
    current["change"]["before"] = json!({"name":"safe"});
    let mut update = change("tags", "update");
    update["change"]["importing"] = json!({"id":"ID_SECRET"});
    update["change"]["after"] = json!({"tags":{"ID_SECRET-suffix":"value"}});
    let blocks = "  # example.gone will be destroyed\n  - resource \"example\" \"gone\" {\n      - name = \"safe\" -> null\n    }\n\n  # example.gone (deposed object d01) will be destroyed\n  # (left over from a partially-failed replacement of this instance)\n  - resource \"example\" \"gone\" {\n      - computed = \"record/ID_SECRET\" -> null\n    }\n\n  # example.tags will be updated in-place\n  ~ resource \"example\" \"tags\" {\n      + tags = { \"ID_SECRET-suffix\" = \"value\" }\n    }\n";
    let (diff, log) = project(&[old, current, update], blocks);
    assert!(!diff.incomplete());
    assert!(diff.text().contains("name = \"safe\""));
    assert!(
        diff.text()
            .contains("  # example.gone (deposed object d01)\n")
    );
    assert_eq!(log.matches("sensitive attributes hidden").count(), 2);
}

#[test]
fn large_resources_do_not_hide_the_next_change_or_cut_the_run_log() {
    let mut blocks = String::new();
    let mut changes = Vec::new();
    for i in 0..8 {
        let name = format!("item{i}");
        if i == 1 {
            changes.push(change(&name, "delete"));
            blocks.push_str(
                "  # example.item1 will be destroyed\n  - resource \"example\" \"item1\" {}\n",
            );
        } else {
            changes.push(change(&name, "create"));
            blocks.push_str(&format!("  # example.{name} will be created\n  + resource \"example\" \"{name}\" {{\n      + note = \"{}\"\n    }}\n", "界".repeat(50_000)));
        }
    }
    let (diff, log) = project(&changes, &blocks);
    assert!(diff.text().contains("- resource \"example\" \"item1\""));
    assert!(diff.text().contains(CUT));
    assert!(diff.truncated() && !diff.incomplete());
    assert!(diff.text().len() <= DESTINATION_BYTES);
    assert_eq!(log.matches('界').count(), 7 * 50_000);
}
