//! Only a successful plan step on this release can supply its plan display.

use std::collections::HashMap;

use forage_core::integrations::github_pr::{FailureReason, PlanView, PreviewState};
use forage_core::platform::{ReleaseIntentState, ReleaseStepState};
use forage_grpc::Artifact;

pub(super) const MARKER_KEY: &str = "forest_pr_preview";
pub(super) const PLAN_STATE_KEY: &str = "forest_pr_plan_state";
pub(super) const PLAN_SUMMARY_KEY: &str = "forest_pr_plan_summary";
pub(super) const PLAN_DIFF_KEY: &str = "forest_pr_plan_diff";
const PLAN_FAILURE_KEY: &str = "forest_pr_plan_failure";

pub(super) fn saved_step<'a>(
    annotation: &Artifact,
    intent: &'a ReleaseIntentState,
) -> Option<&'a ReleaseStepState> {
    let id = annotation
        .metadata
        .get(PLAN_STATE_KEY)?
        .strip_prefix("release:")?;
    let step = intent
        .steps
        .iter()
        .find(|step| step.release_id == id && step.status == "SUCCEEDED")?;
    intent
        .stages
        .iter()
        .any(|stage| {
            stage.stage_type == "plan"
                && step.stage_id.as_ref() == Some(&stage.stage_id)
                && stage.release_ids.contains(&step.release_id)
        })
        .then_some(step)
}

pub(super) fn plan_outcome<'a>(
    metadata: &HashMap<String, String>,
    summary: Option<&'a forest_plan_summary::PublicPlanSummary>,
) -> (PreviewState, PlanView<'a>) {
    match (metadata.get(PLAN_STATE_KEY).map(String::as_str), summary) {
        (Some("ready"), Some(summary)) => (PreviewState::Ready, PlanView::Ready(summary)),
        (Some("ready"), None) => (
            PreviewState::Failed,
            PlanView::Failed(FailureReason::UnsupportedSummary),
        ),
        (Some("failed"), _) => match metadata.get(PLAN_FAILURE_KEY).map(String::as_str) {
            Some("unsupported_summary") => (
                PreviewState::Failed,
                PlanView::Failed(FailureReason::UnsupportedSummary),
            ),
            Some("timed_out") => (
                PreviewState::Failed,
                PlanView::Failed(FailureReason::TimedOut),
            ),
            Some("stale") => (PreviewState::Stale, PlanView::Stale),
            Some("unavailable") => (PreviewState::Unavailable, PlanView::Unavailable),
            _ => (
                PreviewState::Failed,
                PlanView::Failed(FailureReason::ExecutionFailed),
            ),
        },
        _ => (PreviewState::Pending, PlanView::Pending),
    }
}
