use forage_ui::plan::PlanText;
use serde_json::Value;

const CASES: &str = include_str!("../../../frontend/src/lib/plan-cases.json");

#[test]
fn only_the_forest_header_is_separated_from_the_plan() {
    let cases: Vec<Value> = serde_json::from_str(CASES).unwrap();
    for case in &cases {
        let name = &case["name"];
        let text = case["text"].as_str().unwrap();
        let parsed = PlanText::parse(text);
        assert_eq!(parsed.summary, case["summary"].as_str(), "{name}");
        assert_eq!(parsed.body, case["body"].as_str().unwrap_or(text), "{name}");
    }
}

#[test]
fn folds_many_lines_and_oversize_single_lines() {
    let forty_lines = "refresh\n".repeat(40);
    assert!(!PlanText::parse(&forty_lines).long);
    assert!(PlanText::parse(&format!("{forty_lines}\n")).long);
    let full_line = "🌱".repeat(2048);
    assert!(!PlanText::parse(&full_line).long);
    assert!(PlanText::parse(&format!("{full_line}x")).long);
}
