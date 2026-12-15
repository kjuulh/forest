use std::fmt::{self, Write};

use forest_plan_summary::{PlanAction, PublishedChange};

use super::super::*;
use super::{Markdown, scope};

const MAX_IDENTITIES: usize = 100;
const ACTION_GROUPS: [(PlanAction, &str, &str); 5] = [
    (PlanAction::Replace, "Replace", "- REPLACE"),
    (PlanAction::Delete, "Destroy", "- DESTROY"),
    (PlanAction::Import, "Import", "+ IMPORT"),
    (PlanAction::Create, "Create", "+ CREATE"),
    (PlanAction::Update, "Update", "! UPDATE"),
];

pub(super) fn previews(out: &mut Markdown, plans: &[PreviewPlan<'_>]) -> fmt::Result {
    out.write_str("\n## Speculative plans\n\nThese plans cannot be applied. Individual preview plans are not linked here.\n")?;
    for plan in plans {
        out.block(|out| {
            scope(out, plan.scope)?;
            facts(out, plan.plan)
        })?;
    }
    Ok(())
}

pub(super) fn facts(out: &mut Markdown, plan: PlanView<'_>) -> fmt::Result {
    match plan {
        PlanView::Ready(summary) => {
            let counts = summary.counts();
            writeln!(
                out,
                "  - Plan: {} to import, {} to add, {} to change, {} to destroy · **REPLACE**: {}",
                counts.imported, counts.added, counts.changed, counts.destroyed, counts.replaced
            )?;
            if counts.destroyed > 0 {
                out.write_str("  - **DESTROY**: destroy totals include replacement legs.\n")?;
            }
            Ok(())
        }
        PlanView::Pending => out.write_str("  - Plan pending.\n"),
        PlanView::Failed(reason) => writeln!(out, "  - Plan failed; inspect Forest ({reason})."),
        PlanView::Unavailable => out.write_str("  - Plan unavailable.\n"),
        PlanView::Stale => out.write_str("  - Plan stale; current changes are not known.\n"),
    }
}

impl fmt::Display for FailureReason {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        out.write_str(match self {
            Self::ExecutionFailed => "execution failed",
            Self::TimedOut => "timed out",
            Self::UnsupportedSummary => "summary unsupported",
        })
    }
}

#[derive(Default)]
struct IdentityBudget {
    shown: usize,
    omitted: bool,
}

pub(super) fn details(out: &mut Markdown, rollout: &Rollout<'_>) -> fmt::Result {
    let mut budget = IdentityBudget::default();
    match rollout {
        Rollout::Open { plans, .. } => {
            for plan in *plans {
                if let PlanView::Ready(summary) = plan.plan {
                    budget.plan(out, plan.scope, None, summary)?;
                }
            }
        }
        Rollout::Merged { stages, .. } => {
            for stage in *stages {
                if let StageActivity::Plan(PlanView::Ready(summary)) = stage.activity {
                    budget.plan(out, stage.scope, Some(stage.stage), summary)?;
                }
            }
        }
        Rollout::ClosedUnmerged => {}
    }
    if budget.omitted {
        out.write_str(
            "\nAdditional resource identities omitted; plan totals include all changes.\n",
        )?;
    }
    Ok(())
}

impl IdentityBudget {
    fn plan(
        &mut self,
        out: &mut Markdown,
        plan_scope: Scope<'_>,
        stage: Option<ForestId<'_>>,
        summary: &PublicPlanSummary,
    ) -> fmt::Result {
        self.omitted |= summary.omitted_changes() > 0;
        if summary.changes().is_empty() || !self.has_room() {
            return Ok(());
        }
        out.block(|out| {
            if self.shown == 0 {
                out.write_str("\n## Resource identities\n")?;
            }
            writeln!(out)?;
            scope(out, plan_scope)?;
            if let Some(stage) = stage {
                writeln!(out, "  - Stage: {}", Label(stage.0))?;
            }
            Ok(())
        })?;
        for (action, heading, prefix) in ACTION_GROUPS {
            let mut changes = summary
                .changes()
                .iter()
                .filter(|change| change.action == action)
                .peekable();
            if changes.peek().is_none() {
                continue;
            }
            if !self.has_room() {
                break;
            }
            out.block(|out| self.group(out, action, heading, prefix, changes))?;
        }
        Ok(())
    }

    // Called only when another identity exists: reaching the cap on the final
    // row is not by itself an omission.
    fn has_room(&mut self) -> bool {
        let full = self.shown == MAX_IDENTITIES;
        self.omitted |= full;
        !full
    }

    fn group<'a>(
        &mut self,
        out: &mut Markdown,
        action: PlanAction,
        heading: &str,
        prefix: &str,
        changes: impl Iterator<Item = &'a PublishedChange>,
    ) -> fmt::Result {
        write!(
            out,
            "\n<details>\n<summary>{heading}</summary>\n\n```diff\n"
        )?;
        for change in changes {
            if !self.has_room() {
                break;
            }
            // The domain reducer emits only [A-Za-z0-9_.-] labels and a
            // hexadecimal fingerprint, so the fence cannot be terminated.
            let also_imported = if action != PlanAction::Import && change.importing {
                " (also imported)"
            } else {
                ""
            };
            writeln!(out, "{prefix} {}{also_imported}", change.address())?;
            self.shown += 1;
        }
        out.write_str("```\n\n</details>\n")
    }
}
