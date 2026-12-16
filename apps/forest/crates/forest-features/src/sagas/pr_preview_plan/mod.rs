//! Bounded, value-free project of a preview plan for the PR renderer.

use std::collections::BTreeMap;

use forest_plan_summary::{PublicPlanSummary, summarize_plan};

pub const FAILURE_UNSUPPORTED_SUMMARY: &str = "unsupported_summary";

/// Reduce a `show -json` document to the opaque public summary stored on the
/// annotation. The serialized form matches `read_opaque_worker_summary`, so
/// Forage never sees values, addresses or diagnostics.
pub fn opaque_summary_json(
    plan: &serde_json::Value,
    address_key: &[u8; 32],
) -> Result<String, String> {
    let summary: PublicPlanSummary = summarize_plan(plan, address_key, &BTreeMap::new())
        .map_err(|_| FAILURE_UNSUPPORTED_SUMMARY.to_owned())?;
    serde_json::to_string(&summary).map_err(|_| FAILURE_UNSUPPORTED_SUMMARY.to_owned())
}
