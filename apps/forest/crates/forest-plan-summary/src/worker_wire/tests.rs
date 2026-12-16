use serde_json::{Value, json};

use super::super::summarize_plan;
use super::*;

fn plan(rows: Vec<Value>) -> Value {
    json!({
        "format_version": "1.2", "complete": true, "applyable": true, "errored": false,
        "planned_values": {}, "configuration": {}, "resource_changes": rows,
    })
}

fn row(i: usize, actions: &[&str], importing: bool) -> Value {
    let mut row = json!({
        "address": format!("secret resource name[{i}]"),
        "mode": "managed",
        "change": {"actions":actions, "before":{"private":"secret plan value"}},
    });
    if importing {
        row["change"]["importing"] = json!({"id":"secret import ID"});
    }
    row
}

#[test]
fn a_worker_summary_round_trips_truncated_mixed_actions_without_raw_values() {
    let mut rows = vec![row(0, &["forget"], false)];
    rows.extend((1..100).map(|i| row(i, &["update"], false)));
    rows.push(row(100, &["create", "delete"], true));
    rows.push(row(101, &["no-op"], true));
    rows.push(row(102, &["forget", "create"], false));
    let published = summarize_plan(&plan(rows), &[7; 32], &Default::default()).unwrap();
    let bytes = serde_json::to_vec(&published).unwrap();
    assert!(!String::from_utf8_lossy(&bytes).contains("secret"));
    let received = read_opaque_worker_summary(&bytes).unwrap();
    assert_eq!(received, published);
    assert_eq!(received.counts().imported, 2);
    assert_eq!(received.counts().added, 2);
    assert_eq!(received.counts().destroyed, 1);
    assert_eq!(received.counts().replaced, 1);
    assert_eq!(received.counts().forgotten, 2);
    assert_eq!(received.omitted_changes(), 3);

    let mut invalid = serde_json::to_value(received).unwrap();
    invalid["counts"]["forgotten"] = json!(1);
    assert_eq!(
        read_opaque_worker_summary(&serde_json::to_vec(&invalid).unwrap()),
        Err(SummaryError::InvalidPlan)
    );
}

#[test]
fn omitted_rows_cannot_overflow_the_full_change_count() {
    let rows = (0..100).map(|i| row(i, &["update"], false)).collect();
    let good = summarize_plan(&plan(rows), &[7; 32], &Default::default()).unwrap();
    let mut invalid = serde_json::to_value(good).unwrap();
    invalid["omitted_changes"] = json!(usize::MAX);
    invalid["counts"]["imported"] = json!(usize::MAX);
    assert_eq!(
        read_opaque_worker_summary(&serde_json::to_vec(&invalid).unwrap()),
        Err(SummaryError::InvalidPlan)
    );
}

#[test]
fn worker_responses_cannot_smuggle_unredacted_strings_or_private_fields() {
    let good = summarize_plan(
        &plan(vec![row(0, &["update"], false)]),
        &[7; 32],
        &Default::default(),
    )
    .unwrap();
    let base = serde_json::to_value(good).unwrap();
    for (field, value) in [
        (
            "/changes/0/address",
            json!("customer-supplied-unreviewed-address"),
        ),
        (
            "/changes/0/address",
            json!(format!("raw-label#{}", "a".repeat(64))),
        ),
        ("/counts/destroyed", json!(1)),
        ("/omitted_changes", json!(1)),
        ("/changes/0/action", json!("import")),
    ] {
        let mut bad = base.clone();
        *bad.pointer_mut(field).unwrap() = value;
        assert_eq!(
            read_opaque_worker_summary(&serde_json::to_vec(&bad).unwrap()),
            Err(SummaryError::InvalidPlan)
        );
    }
    let mut bad = base.clone();
    bad["changes"][0]["before"] = json!("secret value");
    assert_eq!(
        read_opaque_worker_summary(&serde_json::to_vec(&bad).unwrap()),
        Err(SummaryError::InvalidPlan)
    );
    let mut oversize = serde_json::to_vec(&base).unwrap();
    oversize.resize(MAX_WIRE_BYTES + 1, b' ');
    assert_eq!(
        read_opaque_worker_summary(&oversize),
        Err(SummaryError::InvalidPlan)
    );
}
