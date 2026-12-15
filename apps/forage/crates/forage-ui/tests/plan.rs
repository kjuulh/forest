use forage_ui::plan::PlanText;
use serde_json::{Value, json};

const CASES: &str = include_str!("../../../frontend/src/lib/plan-cases.json");

#[test]
fn parses_the_cases_shared_with_the_timeline() {
    let cases: Vec<Value> = serde_json::from_str(CASES).unwrap();
    assert!(!cases.is_empty());
    for case in &cases {
        let name = &case["name"];
        let text = case["text"].as_str().unwrap();
        let parsed = PlanText::parse(text);
        let summaries: Vec<Value> = parsed
            .summaries
            .iter()
            .map(|s| {
                json!({
                    "root": s.root,
                    "counts": s.counts.iter().map(|c| json!({
                        "count": c.count,
                        "action": c.action,
                        "tone": c.tone(),
                    })).collect::<Vec<_>>(),
                })
            })
            .collect();
        assert_eq!(Value::from(summaries), case["summaries"], "{name}");
        assert_eq!(json!(parsed.refresh_lines), case["refresh_lines"], "{name}");
        let joined: String = parsed.segments.iter().map(|s| s.text).collect();
        assert_eq!(joined, text, "{name}");
        if let Some(expected) = case.get("segments") {
            let segments: Vec<Value> = parsed
                .segments
                .iter()
                .map(|s| json!({ "refresh": s.refresh, "text": s.text }))
                .collect();
            assert_eq!(&Value::from(segments), expected, "{name}");
        }
    }
}

#[test]
fn colours_each_tone_from_the_palette() {
    let parsed = PlanText::parse(
        "Plan: 1 to import, 1 to add, 1 to change, 1 to destroy, 1 to forget, 0 to add.\n",
    );
    let classes: Vec<&str> = parsed.summaries[0]
        .counts
        .iter()
        .map(|c| c.classes())
        .collect();
    assert_eq!(
        classes,
        [
            "text-blue-700 font-semibold",
            "text-green-700 font-semibold",
            "text-amber-700 font-semibold",
            "text-red-700 font-semibold",
            "text-gray-800 font-semibold",
            "text-gray-500",
        ]
    );
}

#[test]
fn labels_the_refresh_toggle_with_its_count() {
    assert_eq!(
        PlanText::parse("a: Reading...\n").refresh_toggle_label(),
        "Show 1 refresh line"
    );
    assert_eq!(
        PlanText::parse("a: Reading...\nb: Reading...\n").refresh_toggle_label(),
        "Show 2 refresh lines"
    );
}
