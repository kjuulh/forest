use std::fmt::{self, Write};

use super::super::*;
use super::{Link, Markdown, project_url};

const INLINE_BYTES: usize = 4 * 1024;
const INLINE_LINES: usize = 30;
const EXCERPT_BYTES: usize = 12 * 1024;
const CLOSE_DETAILS: &str = "\n</details>\n\n";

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
    let _ = out.block(|out| display(out, origin, plan, true));
    out.limit = limit;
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
    if matches!(plan.plan, PlanView::Ready(_))
        && plan.diff.is_some_and(|diff| !diff.text().is_empty())
    {
        write!(
            out,
            " · [View highlighted plan in Forest]({})",
            run(origin, plan)
        )?;
    } else if link {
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
    let (excerpt, fence) = fenced_text(text);
    out.write_str("\n")?;
    if !diff.truncated()
        && excerpt.len() == text.len()
        && text.len() <= INLINE_BYTES
        && text.lines().take(INLINE_LINES + 1).count() <= INLINE_LINES
        && out
            .block(|out| {
                writeln!(out, "{fence}diff")?;
                code(out, text)?;
                writeln!(out, "{fence}")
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
    const CUT_NOTICE: &str = "\nPlan excerpt truncated.\n";
    let end = if already_folded { "" } else { CLOSE_DETAILS };
    let limit = out.limit;
    if limit - out.text.len() >= 2 * fence.len() + 6 + CUT_NOTICE.len() + end.len() {
        writeln!(out, "{fence}diff")?;
        out.limit = (limit - fence.len() - 1 - CUT_NOTICE.len() - end.len())
            .min(out.text.len() + EXCERPT_BYTES);
        let cut = code(out, excerpt).is_err();
        out.limit = limit;
        writeln!(out, "{fence}")?;
        if cut || diff.truncated() || excerpt.len() < text.len() {
            out.write_str(CUT_NOTICE)?;
        }
    }
    out.write_str(end)
}

fn fenced_text(text: &str) -> (&str, String) {
    // Bound the fence overhead even when native text contains long literal runs.
    const MAX_FENCE: usize = 16;
    let mut fence = 3;
    let mut end = 0;
    for line in text.split_inclusive(['\r', '\n']) {
        let rest = line.trim_start_matches(' ');
        if line.len() - rest.len() <= 3 {
            let min = rest.bytes().take_while(|&byte| byte == b'`').count() + 1;
            if min > MAX_FENCE {
                break;
            }
            fence = fence.max(min);
        }
        end += line.len();
    }
    (&text[..end], "`".repeat(fence))
}

fn code(out: &mut Markdown, text: &str) -> fmt::Result {
    let lines: Vec<_> = text.split_inclusive('\n').collect();
    let mut heredoc_indent = None;
    for (at, line) in lines.iter().enumerate() {
        out.block(|out| {
            let rest = line.trim_start_matches(' ');
            let indent = line.len() - rest.len();
            if let Some(open_indent) = heredoc_indent {
                if indent <= open_indent
                    && matches!(
                        rest.trim_end(),
                        "EOT" | "EOT," | "EOT -> null" | "EOT -> null,"
                    )
                {
                    heredoc_indent = None;
                }
                out.write_str(line)?;
            } else {
                let trimmed = rest.trim_end();
                if trimmed.ends_with("<<-EOT") || trimmed.ends_with("<<-EOT # forces replacement") {
                    let marker = rest
                        .split_once(' ')
                        .filter(|(marker, _)| matches!(*marker, "+" | "-" | "~" | "-/+" | "+/-"));
                    heredoc_indent =
                        Some(indent + marker.map_or(0, |(marker, _)| marker.len() + 1));
                }
                let comment = line.starts_with("  # ");
                let action = if comment {
                    lines[at..]
                        .iter()
                        .find(|next| !next.starts_with("  # "))
                        .and_then(|next| header(next))
                } else {
                    header(line)
                };
                match action {
                    Some(_) if line.starts_with("  # (") => out.write_str(line)?,
                    Some(marker) if comment => {
                        out.write_str(&marker[..1])?;
                        out.write_str(&line[1..])?;
                    }
                    Some(marker) => {
                        out.write_str(marker)?;
                        out.write_str(&"    "[marker.len()..])?;
                        out.write_str(&line[4..])?;
                    }
                    None => out.write_str(line)?,
                }
            }
            if !line.ends_with('\n') {
                out.write_char('\n')?;
            }
            Ok(())
        })?;
    }
    Ok(())
}

fn header(line: &str) -> Option<&str> {
    let marker = line.get(..3)?.trim_start_matches(' ');
    let keyword = line.get(3..)?.strip_prefix(' ')?;
    (matches!(marker, "+" | "-" | "-/+" | "+/-")
        && keyword.starts_with(|ch: char| !ch.is_whitespace())
        && (keyword.starts_with("resource \"")
            || keyword.starts_with("data \"")
            || !keyword.contains(" = ")))
    .then_some(marker)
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
