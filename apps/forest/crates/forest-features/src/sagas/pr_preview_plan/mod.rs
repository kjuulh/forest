//! The opaque counts contract stays independent of the pilot's display excerpt.

use std::collections::BTreeMap;

use forest_plan_summary::{preview::PreviewDiff, summarize_plan};
use serde_json::Value;

pub const FAILURE_UNSUPPORTED_SUMMARY: &str = "unsupported_summary";

pub struct PreviewReport {
    pub summary_json: String,
    pub diff_json: String,
    pub resources: String,
    pub totals: String,
}

impl PreviewReport {
    /// The caller checks the pin and grant, then cleans up before releasing either view.
    pub fn from_plan(
        plan: &Value,
        address_key: &[u8; 32],
        masked_display: &str,
    ) -> Result<Self, &'static str> {
        let summary = summarize_plan(plan, address_key, &BTreeMap::new())
            .map_err(|_| FAILURE_UNSUPPORTED_SUMMARY)?;
        let mut resources = String::new();
        let diff = PreviewDiff::from_masked_plan(masked_display, plan, |block| {
            resources.push_str(block);
        });
        let counts = summary.counts();
        Ok(Self {
            totals: format!(
                "Proposed plan: {} to add, {} to change, {} to destroy. Replacements: {}. Imports: {}. Forget (no destruction): {}.",
                counts.added,
                counts.changed,
                counts.destroyed,
                counts.replaced,
                counts.imported,
                counts.forgotten,
            ),
            summary_json: serde_json::to_string(&summary)
                .map_err(|_| FAILURE_UNSUPPORTED_SUMMARY)?,
            diff_json: serde_json::to_string(&diff).map_err(|_| FAILURE_UNSUPPORTED_SUMMARY)?,
            resources,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn a_redacted_display_does_not_change_the_opaque_worker_contract() {
        let plan = json!({
            "format_version":"1.2", "planned_values":{}, "configuration":{},
            "resource_changes":[{"address":"example.name", "type":"example", "name":"name", "change":{
                "actions":["update"], "importing":{"id":"IMPORT_SECRET"},
                "after":{"password":"NEW_SECRET"}, "after_sensitive":{"password":true}
            }}]
        });
        let display = "OpenTofu will perform the following actions:\n\n  # example.name will be updated in-place\n  ~ resource \"example\" \"name\" {\n      ~ password = (sensitive value)\n      ~ label = \"old\" -> \"new\"\n    }\n\nPlan: 1 to change.\n";
        let report = PreviewReport::from_plan(&plan, &[42; 32], display).unwrap();
        assert_eq!(
            report.totals,
            "Proposed plan: 0 to add, 1 to change, 0 to destroy. Replacements: 0. Imports: 1. Forget (no destruction): 0."
        );
        let excerpt = PreviewDiff::read(&report.diff_json).unwrap();
        assert!(excerpt.text().contains(&report.resources));
        assert!(excerpt.text().contains("  # example.name\n"));
        assert!(excerpt.text().contains("label = \"old\" -> \"new\""));
        assert!(!report.diff_json.contains("SECRET"));
        assert!(!report.summary_json.contains("SECRET"));
        let summary =
            forest_plan_summary::read_opaque_worker_summary(report.summary_json.as_bytes())
                .unwrap();
        assert_eq!(summary.counts().imported, 1);
        assert_eq!(summary.counts().changed, 1);
    }
}
