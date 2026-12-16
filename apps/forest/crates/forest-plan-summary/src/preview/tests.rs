use super::*;

#[test]
fn a_short_excerpt_preserves_native_text_in_order() {
    let display = "\nthing: Refreshing state...\n\n  # thing will be forgotten\n\nPlan: 0 to add, 0 to change, 0 to destroy, 1 to forget.\n";
    let json = serde_json::to_string(&PreviewDiff::from_masked_plan(display)).unwrap();
    let diff = PreviewDiff::read(&json).unwrap();
    assert_eq!(diff.text(), display);
    assert!(!diff.truncated());
}

#[test]
fn a_long_excerpt_keeps_the_native_plan_after_refresh_within_the_limit() {
    let plan = "  # resource will be created\n\nPlan: 1 to add, 0 to change, 0 to destroy.\n";
    let display = format!("{}{}", "é: Refreshing state...\n".repeat(MAX_BYTES), plan);
    let excerpt = PreviewDiff::from_masked_plan(&display);
    assert!(excerpt.truncated());
    assert!(excerpt.text().ends_with(plan));
    assert!(display.ends_with(excerpt.text()));
    assert!(excerpt.text().len() <= MAX_BYTES);
}
