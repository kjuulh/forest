use std::fmt::{self, Write};

use super::super::*;
use super::{Link, Markdown, labels, plans, project_url, release_url, scope};

pub(super) fn link(
    out: &mut Markdown,
    origin: &ForestOrigin,
    project: ProjectRef<'_>,
    stages: &[StageProgress<'_>],
) -> fmt::Result {
    for stage in stages {
        if let Some(Approval {
            state: ApprovalState::Waiting { review_stage },
            ..
        }) = stage.approval
        {
            let anchor = crate::integrations::slack_release::anchor_id(review_stage.0);
            return writeln!(
                out,
                " · [Review in Forest]({}#plan-{anchor})\n",
                release_url(origin, stage)
            );
        }
    }
    let url = stages.first().map_or_else(
        || project_url(origin, project),
        |stage| release_url(origin, stage),
    );
    writeln!(out, " · [View in Forest]({url})\n")
}

pub(super) fn released(
    out: &mut Markdown,
    origin: &ForestOrigin,
    project: ProjectRef<'_>,
    release: ForestId<'_>,
    stages: &[ReleaseStage<'_>],
) -> fmt::Result {
    let url = Link {
        release: Some(release.0),
        ..project_url(origin, project)
    };
    let waiting = stages
        .iter()
        .any(|stage| stage.status == StageStatus::WaitingForApproval);
    writeln!(
        out,
        " · [{} in Forest]({url})\n",
        if waiting { "Review" } else { "View" }
    )?;
    for stage in stages {
        out.block(|out| {
            write!(out, "- {}", stage.name)?;
            if let Some(environment) = stage.environment {
                write!(out, " · {environment}")?;
            }
            write!(
                out,
                " · {}",
                match stage.status {
                    StageStatus::Pending => "Pending",
                    StageStatus::Running => "Running",
                    StageStatus::WaitingForApproval => "**Waiting for approval**",
                    StageStatus::Succeeded => "Succeeded",
                    StageStatus::Skipped => "Skipped",
                    StageStatus::Failed => "**Failed**",
                    StageStatus::Rejected => "**Rejected**",
                    StageStatus::Cancelled => "Cancelled",
                    StageStatus::Superseded => "Superseded",
                }
            )?;
            if let Some(reason) = stage.approval_reason {
                write!(out, " · {reason}")?;
            }
            writeln!(out)
        })?;
    }
    Ok(())
}

pub(super) fn released_details(out: &mut Markdown, stages: &[ReleaseStage<'_>]) -> fmt::Result {
    let mut last = None;
    for stage in stages {
        if last != Some(stage.intent.0) {
            last = Some(stage.intent.0);
            out.block(|out| writeln!(out, "Intent: {}", stage.intent))?;
        }
    }
    Ok(())
}

pub(super) fn details(out: &mut Markdown, stages: &[StageProgress<'_>]) -> fmt::Result {
    for stage in stages {
        out.block(|out| {
            scope(out, stage.scope)?;
            writeln!(
                out,
                "  - Release: {} · Intent: {} · Stage: {}",
                Label(stage.release.0),
                stage.intent,
                Label(stage.stage.0)
            )?;
            if let Some(approval) = stage.approval {
                approval_facts(out, approval)?;
            }
            activity_facts(out, stage.activity)?;
            stage_result(out, stage)
        })?;
    }
    Ok(())
}

fn approval_facts(out: &mut Markdown, approval: Approval<'_>) -> fmt::Result {
    for (name, people) in [
        ("Eligible", approval.eligible),
        ("Notified", approval.notified),
    ] {
        if !people.is_empty() {
            write!(out, "  - {name}: ")?;
            labels(out, people)?;
            writeln!(out)?;
        }
    }
    match approval.state {
        ApprovalState::Waiting { .. } => Ok(()),
        ApprovalState::Approved { actor } => writeln!(out, "  - Approved by {actor}"),
        ApprovalState::Rejected { actor } => writeln!(out, "  - Rejected by {actor}"),
    }
}

fn activity_facts(out: &mut Markdown, activity: StageActivity<'_>) -> fmt::Result {
    match activity {
        StageActivity::Pending => Ok(()),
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

fn stage_result(out: &mut Markdown, stage: &StageProgress<'_>) -> fmt::Result {
    match stage.activity {
        StageActivity::Applied { state, .. } => applied_state(out, state),
        StageActivity::Failed {
            partial_receipts, ..
        }
        | StageActivity::Interrupted { partial_receipts } => {
            out.block(|out| {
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
