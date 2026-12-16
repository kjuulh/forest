use std::fmt::{self, Write};

use super::super::*;
use super::{Markdown, labels, plans, release_url, scope};

pub(super) fn merged(
    out: &mut Markdown,
    origin: &ForestOrigin,
    merge_sha: &CommitSha,
    stages: &[StageProgress<'_>],
) -> fmt::Result {
    out.block(|out| {
        writeln!(
            out,
            "\n## Plans and progress\n\nMerge commit: {}",
            Label(merge_sha.as_str())
        )
    })?;
    for stage in stages {
        out.block(|out| {
            stage_identity(out, origin, stage)?;
            if let Some(approval) = stage.approval {
                approval_facts(out, origin, stage, approval)?;
            }
            activity_facts(out, stage.activity)
        })?;
    }
    out.write_str("\n## Result\n")?;
    for stage in stages {
        stage_result(out, origin, stage)?;
    }
    Ok(())
}

fn stage_identity(
    out: &mut Markdown,
    origin: &ForestOrigin,
    stage: &StageProgress<'_>,
) -> fmt::Result {
    scope(out, stage.scope)?;
    writeln!(
        out,
        "  - Release: {} · Intent: {} · Stage: {} · [View release in Forest]({})",
        Label(stage.release.0),
        stage.intent,
        Label(stage.stage.0),
        release_url(origin, stage)
    )
}

fn approval_facts(
    out: &mut Markdown,
    origin: &ForestOrigin,
    stage: &StageProgress<'_>,
    approval: Approval<'_>,
) -> fmt::Result {
    out.write_str("  - Eligible: ")?;
    labels(out, approval.eligible)?;
    out.write_str(" · Notified: ")?;
    labels(out, approval.notified)?;
    writeln!(out)?;
    match approval.state {
        ApprovalState::Waiting { review_stage } => {
            let anchor = crate::integrations::slack_release::anchor_id(review_stage.0);
            writeln!(
                out,
                "  - Waiting for approval · [Review in Forest]({}#plan-{anchor})",
                release_url(origin, stage)
            )
        }
        ApprovalState::Approved { actor } => writeln!(out, "  - Approved by {actor}"),
        ApprovalState::Rejected { actor } => writeln!(out, "  - Rejected by {actor}"),
    }
}

fn activity_facts(out: &mut Markdown, activity: StageActivity<'_>) -> fmt::Result {
    match activity {
        StageActivity::Pending => out.write_str("  - Pending.\n"),
        StageActivity::Approved => out.write_str("  - Plan approved.\n"),
        StageActivity::Rejected => out.write_str("  - Plan rejected.\n"),
        StageActivity::Superseded => out.write_str("  - Superseded.\n"),
        StageActivity::Plan(plan) => plans::facts(out, plan),
        StageActivity::Applying => out.write_str("  - Apply in progress.\n"),
        StageActivity::Deployed => out.write_str("  - Deployed.\n"),
        StageActivity::Applied { counts, state } => apply_facts(out, counts, state),
        StageActivity::Failed { reason, .. } => {
            writeln!(out, "  - Stage failed; inspect Forest ({reason}).")
        }
        StageActivity::Interrupted { .. } => {
            out.write_str("  - Interrupted; final apply outcome unknown.\n")
        }
        StageActivity::Skipped => out.write_str("  - Skipped.\n"),
        StageActivity::Cancelled => out.write_str("  - Cancelled.\n"),
    }
}

fn apply_facts(
    out: &mut Markdown,
    counts: Option<ApplyCounts>,
    state: AppliedState<'_>,
) -> fmt::Result {
    out.write_str(if matches!(state, AppliedState::Unknown) {
        "  - Apply reported complete; state receipt unknown.\n"
    } else {
        "  - Apply complete!\n"
    })?;
    match counts {
        Some(counts) => writeln!(
            out,
            "  - {} imported, {} added, {} changed, {} destroyed",
            counts.imported, counts.added, counts.changed, counts.destroyed
        ),
        None => out.write_str("  - Actual apply counts unavailable.\n"),
    }
}

fn stage_result(
    out: &mut Markdown,
    origin: &ForestOrigin,
    stage: &StageProgress<'_>,
) -> fmt::Result {
    match stage.activity {
        StageActivity::Deployed => out.block(|out| {
            stage_identity(out, origin, stage)?;
            out.write_str("  - Deployment complete.\n")
        }),
        StageActivity::Applied { state, .. } => {
            out.block(|out| stage_identity(out, origin, stage))?;
            applied_state(out, state)
        }
        StageActivity::Failed {
            partial_receipts, ..
        }
        | StageActivity::Interrupted { partial_receipts } => {
            out.block(|out| {
                stage_identity(out, origin, stage)?;
                out.write_str(if partial_receipts.is_empty() {
                    "  - State receipt unknown.\n"
                } else {
                    "  - Partial state writes:\n"
                })
            })?;
            receipts(out, partial_receipts.iter())
        }
        _ => Ok(()),
    }
}

fn applied_state(out: &mut Markdown, state: AppliedState<'_>) -> fmt::Result {
    match state {
        AppliedState::Written { first, later } => {
            receipts(out, std::iter::once(&first).chain(later))
        }
        AppliedState::NoWrite { starting_version } => out.block(|out| {
            writeln!(
                out,
                "  - No new state version. Starting version: {starting_version}"
            )
        }),
        AppliedState::Unknown => out.write_str("  - State receipt unknown.\n"),
    }
}

fn receipts<'a>(
    out: &mut Markdown,
    receipts: impl IntoIterator<Item = &'a StateReceipt<'a>>,
) -> fmt::Result {
    for receipt in receipts {
        out.block(|out| {
            writeln!(
                out,
                "  - State version {} · serial {} · write {} · root {} · execution {} · fence {}",
                receipt.state_version,
                receipt.serial,
                receipt.write_sequence,
                receipt.root,
                receipt.execution,
                receipt.fence
            )
        })?;
    }
    Ok(())
}
