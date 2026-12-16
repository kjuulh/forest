use std::fmt::{self, Write};

use forest_plan_summary::{PlanAction, PublishedChange};

use super::super::*;
use super::{Link, Markdown, project_url, scope};

const MAX_IDENTITIES: usize = 100;
const ACTION_GROUPS: [(PlanAction, &str, &str); 7] = [
    (PlanAction::Replace, "Replace", "- REPLACE"),
    (PlanAction::Delete, "Destroy", "- DESTROY"),
    (PlanAction::Import, "Import", "+ IMPORT"),
    (PlanAction::Create, "Create", "+ CREATE"),
    (PlanAction::Update, "Update", "! UPDATE"),
    (PlanAction::Forget, "Forget (no destruction)", "! FORGET"),
    (
        PlanAction::ForgetThenCreate,
        "Forget and create (no destruction)",
        "+ FORGET + CREATE",
    ),
];

pub(super) fn render<'a>(
    out: &mut Markdown,
    origin: &ForestOrigin,
    plans: &'a [PreviewPlan<'a>],
    link_rows: bool,
) -> Result<(), &'a PreviewPlan<'a>> {
    // Even when the summary overflows, destructive changes come first.
    for destructive in [true, false] {
        for plan in plans {
            let destroys = matches!(plan.plan, PlanView::Ready(s) if s.counts().destroyed > 0);
            if destroys == destructive {
                out.block(|out| row(out, origin, plan, link_rows))
                    .map_err(|_| plan)?;
            }
        }
    }
    for plan in plans {
        if let (PlanView::Ready(_), Some(diff)) = (plan.plan, plan.diff)
            && !diff.text().is_empty()
        {
            out.block(|out| display(out, origin, plan, diff))
                .map_err(|_| plan)?;
        }
    }
    Ok(())
}

pub(super) fn run<'a>(origin: &'a ForestOrigin, plan: &PreviewPlan<'a>) -> Link<'a> {
    Link {
        release: Some(plan.release.0),
        ..project_url(origin, plan.scope.project)
    }
}

pub(super) fn previous(
    out: &mut Markdown,
    origin: &ForestOrigin,
    plan: &PreviewPlan<'_>,
) -> fmt::Result {
    out.write_str("\n<details>\n<summary>Last PR preview · not for approval</summary>\n\n")?;
    row(out, origin, plan, true)?;
    if let (PlanView::Ready(_), Some(diff)) = (plan.plan, plan.diff)
        && !diff.text().is_empty()
    {
        out.write_str("\n")?;
        excerpt(out, origin, plan, diff)
    } else {
        out.write_str("\n</details>\n")
    }
}

fn row(
    out: &mut Markdown,
    origin: &ForestOrigin,
    plan: &PreviewPlan<'_>,
    link: bool,
) -> fmt::Result {
    write!(out, "- {} · ", plan.scope.destination)?;
    status(out, plan.plan)?;
    if let PlanView::Ready(summary) = plan.plan {
        match plan.diff {
            Some(diff) => {
                if diff.warnings() != 0 {
                    write!(out, " · **Warnings: {}**", diff.warnings())?;
                }
                if diff.incomplete() && !diff.text().is_empty() {
                    out.write_str(" · **Some resource details unavailable**")?;
                }
            }
            None if !summary.changes().is_empty() => out.write_str(" · Diff unavailable")?,
            None => {}
        }
    }
    if link {
        write!(out, " · [View in Forest]({})", run(origin, plan))?;
    }
    writeln!(out)
}

pub(super) fn facts(out: &mut Markdown, plan: PlanView<'_>) -> fmt::Result {
    out.write_str("  - ")?;
    status(out, plan)?;
    writeln!(out)
}

fn status(out: &mut Markdown, plan: PlanView<'_>) -> fmt::Result {
    match plan {
        PlanView::Ready(summary) => {
            let c = summary.counts();
            write!(out, "{} add · {} change · ", c.added, c.changed)?;
            if c.destroyed > 0 {
                write!(out, "**{} destroy**", c.destroyed)?;
            } else {
                out.write_str("0 destroy")?;
            }
            if c.replaced > 0 {
                write!(
                    out,
                    " · **{} replace** (included in add/destroy)",
                    c.replaced
                )?;
            } else {
                out.write_str(" · 0 replace")?;
            }
            write!(out, " · {} import", c.imported)?;
            if c.forgotten > 0 {
                write!(out, " · {} forget (no destruction)", c.forgotten)?;
            }
            Ok(())
        }
        PlanView::Pending => out.write_str("Plan pending"),
        PlanView::Failed(reason) => write!(out, "Plan failed ({reason})"),
        PlanView::Unavailable => out.write_str("Plan unavailable"),
        PlanView::Stale => out.write_str("Plan stale; current changes unknown"),
    }
}

fn display(
    out: &mut Markdown,
    origin: &ForestOrigin,
    plan: &PreviewPlan<'_>,
    diff: &forest_plan_summary::preview::PreviewDiff,
) -> fmt::Result {
    writeln!(
        out,
        "\n<details>\n<summary>OpenTofu plan · {}</summary>\n",
        plan.scope.destination
    )?;
    excerpt(out, origin, plan, diff)
}

fn excerpt(
    out: &mut Markdown,
    origin: &ForestOrigin,
    plan: &PreviewPlan<'_>,
    diff: &forest_plan_summary::preview::PreviewDiff,
) -> fmt::Result {
    out.write_str("<pre><code>")?;
    let notice = format!(
        "\nTruncated — [full plan in Forest]({}#logs)\n",
        run(origin, plan)
    );
    const CLOSE: &str = "</code></pre>\n";
    const END: &str = "\n</details>\n";
    let limit = out.limit;
    out.limit = limit
        .checked_sub(CLOSE.len() + notice.len() + END.len())
        .filter(|&n| n >= out.text.len())
        .ok_or(fmt::Error)?;
    let cut = code(out, diff.text()).is_err();
    out.limit = limit;
    out.write_str(CLOSE)?;
    if cut || diff.truncated() {
        out.write_str(&notice)?;
    }
    out.write_str(END)
}

// An HTML code block keeps arbitrary runs of backticks literal. Write entities
// atomically so even a budget cut cannot produce markup or a mention.
fn code(out: &mut Markdown, text: &str) -> fmt::Result {
    for ch in text.chars() {
        match ch {
            '<' => out.write_str("&lt;")?,
            '>' => out.write_str("&gt;")?,
            '&' => out.write_str("&amp;")?,
            '@' => out.write_str("&#64;")?,
            '`' => out.write_str("&#96;")?,
            '\n' | '\t' => out.write_char(ch)?,
            '\u{061c}'
            | '\u{200e}'..='\u{200f}'
            | '\u{202a}'..='\u{202e}'
            | '\u{2066}'..='\u{2069}' => out.write_char(' ')?,
            c if c.is_control() => out.write_char(' ')?,
            _ => out.write_char(ch)?,
        }
    }
    Ok(())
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
        Rollout::Open { plans, .. } | Rollout::Released { plans, .. } => {
            for plan in *plans {
                if let PlanView::Ready(summary) = plan.plan {
                    budget.plan(out, plan.scope, None, summary)?;
                }
            }
        }
        Rollout::Merged { stages, plans, .. } => {
            for plan in *plans {
                if let PlanView::Ready(summary) = plan.plan {
                    budget.plan(out, plan.scope, None, summary)?;
                }
            }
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
        write!(out, "\n{heading}\n\n```diff\n")?;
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
        out.write_str("```\n")
    }
}
