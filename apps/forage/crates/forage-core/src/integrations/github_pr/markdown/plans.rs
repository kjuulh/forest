use std::fmt::{self, Write};

use super::super::*;
use super::{Link, Markdown, project_url};

const INLINE_BYTES: usize = 4 * 1024;
const INLINE_LINES: usize = 30;
const EXCERPT_BYTES: usize = 12 * 1024;
const CLOSE_DETAILS: &str = "\n</details>\n\n";
const OPEN_CODE: &str = "<pre><code>";
const CLOSE_CODE: &str = "</code></pre>\n";

pub(super) fn render<'a>(
    out: &mut Markdown,
    origin: &ForestOrigin,
    plans: &'a [PreviewPlan<'a>],
    link_rows: bool,
) -> Result<(), &'a PreviewPlan<'a>> {
    for plan in plans {
        out.block(|out| row(out, origin, plan, link_rows))
            .map_err(|_| plan)?;
        out.block(|out| display(out, origin, plan, false))
            .map_err(|_| plan)?;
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
    let limit = out.limit;
    out.limit = limit
        .checked_sub(CLOSE_DETAILS.len())
        .filter(|&n| n >= out.text.len())
        .ok_or(fmt::Error)?;
    let result = display(out, origin, plan, true);
    out.limit = limit;
    result?;
    out.write_str(CLOSE_DETAILS)
}

fn row(
    out: &mut Markdown,
    origin: &ForestOrigin,
    plan: &PreviewPlan<'_>,
    link: bool,
) -> fmt::Result {
    write!(out, "- {} · ", plan.scope.destination)?;
    if let PlanView::Ready(summary) = plan.plan {
        write!(out, "**{}**", summary.counts())?;
        if plan.diff.is_none() && !summary.changes().is_empty() {
            out.write_str(" · Diff unavailable")?;
        }
    } else {
        status(out, plan.plan)?;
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
        PlanView::Ready(_) => out.write_str("Plan ready"),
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
    already_folded: bool,
) -> fmt::Result {
    let (PlanView::Ready(_), Some(diff)) = (plan.plan, plan.diff) else {
        return Ok(());
    };
    let text = diff.text();
    if text.is_empty() {
        return Ok(());
    }
    out.write_str("\n")?;
    if !diff.truncated()
        && text.len() <= INLINE_BYTES
        && text.lines().take(INLINE_LINES + 1).count() <= INLINE_LINES
        && out
            .block(|out| {
                out.write_str(OPEN_CODE)?;
                code(out, text)?;
                out.write_str(CLOSE_CODE)
            })
            .is_ok()
    {
        return Ok(());
    }
    if !already_folded {
        writeln!(
            out,
            "<details>\n<summary>OpenTofu plan · {}</summary>\n",
            plan.scope.destination
        )?;
    }
    writeln!(out, "[Full plan in Forest]({}#logs)\n", run(origin, plan))?;
    out.write_str(OPEN_CODE)?;
    const CUT_NOTICE: &str = "\nPlan excerpt truncated.\n";
    let end = if already_folded { "" } else { CLOSE_DETAILS };
    let limit = out.limit;
    out.limit = limit
        .checked_sub(CLOSE_CODE.len() + CUT_NOTICE.len() + end.len())
        .filter(|&n| n >= out.text.len())
        .ok_or(fmt::Error)?
        .min(out.text.len() + EXCERPT_BYTES);
    let cut = code(out, text).is_err();
    out.limit = limit;
    out.write_str(CLOSE_CODE)?;
    if cut || diff.truncated() {
        out.write_str(CUT_NOTICE)?;
    }
    out.write_str(end)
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
