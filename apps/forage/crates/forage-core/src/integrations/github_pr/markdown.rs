mod plans;
mod progress;
mod routes;

use std::fmt::{self, Write};

use super::*;

const MAX_BYTES: usize = 32 * 1024;
const TRUNCATED: &str = "\nAdditional details omitted to fit GitHub's size limit.\n";
const TRUST_NOTICE: &str =
    "Forest did not publish rollout details because this pull request is not trusted for previews.";
const VALIDATION_TITLE: &str = "Forest preview — Validation only";

pub(super) fn render<'target>(
    target: &'target PrTarget,
    view: &AnnotationView<'_>,
) -> Result<RenderedAnnotation<'target>, RenderError> {
    let marker = target.comment_marker();
    let mut check_name_override = None;
    let mut validation_notice = None;
    let (check_title, check_state, check_summary) = match view {
        AnnotationView::ValidationOnly(status) => {
            check_name_override = Some(VALIDATION_TITLE);
            validation_notice = Some(match status {
                ValidationStatus::Pending => "No unambiguous GitHub Actions validation result.",
                ValidationStatus::Success => {
                    "GitHub Actions validation passed when Forest checked."
                }
                ValidationStatus::Failure => {
                    "GitHub Actions validation failed when Forest checked."
                }
            });
            let summary = format!(
                "### {VALIDATION_TITLE}\n\nThe `Format and validate` GitHub Actions check reports the result. See the Forest PR comment for the latest observation.\n\nRevision: `{}`. Validation only; no Forest plan run.",
                target.head_sha()
            );
            (
                VALIDATION_TITLE,
                CheckState::Completed(CheckConclusion::Neutral),
                summary,
            )
        }
        AnnotationView::Untrusted => (
            "Rollout details withheld",
            CheckState::InProgress,
            TRUST_NOTICE.to_owned(),
        ),
        AnnotationView::PublicTerminal(reason) => {
            let (title, notice) = match reason {
                PublicTerminal::Superseded => (
                    "Rollout superseded",
                    "This rollout check was cancelled because a new pull request revision replaced it.",
                ),
                PublicTerminal::ClosedUnmerged => (
                    "Closed without merging",
                    "This rollout check was cancelled because the pull request closed without merging.",
                ),
            };
            (
                title,
                CheckState::Completed(CheckConclusion::Cancelled),
                notice.to_owned(),
            )
        }
        AnnotationView::Trusted {
            origin,
            project,
            route,
            rollout,
        } => {
            let (title, state) = check_outcome(rollout);
            let footer = format!("\n[View in Forest]({})\n", project_url(origin, *project));
            // Comment and check share the same projection. Reserve a complete
            // marker, omission notice and authenticated link before writing facts.
            let limit = MAX_BYTES
                .checked_sub(marker.len() + 1 + footer.len() + TRUNCATED.len())
                .ok_or(RenderError::OutputLimit)?;
            let mut out = Markdown {
                text: String::new(),
                limit,
            };
            if render_facts(&mut out, origin, target, route.as_ref(), rollout, title).is_err() {
                out.text.push_str(TRUNCATED);
            }
            out.text.push_str(&footer);
            (title, state, out.text)
        }
    };
    let mut comment_body = marker;
    comment_body
        .reserve(1 + check_summary.len() + validation_notice.map_or(0, |notice| notice.len() + 2));
    comment_body.push('\n');
    comment_body.push_str(&check_summary);
    if let Some(notice) = validation_notice {
        comment_body.push_str("\n\n");
        comment_body.push_str(notice);
    }
    Ok(RenderedAnnotation {
        target,
        comment_body,
        check_name_override,
        check_title,
        check_summary,
        check_state,
    })
}

/// The budget is checked on every write. If a row cannot fit, discard that
/// entire row, including any escape, code fence or HTML element it started.
struct Markdown {
    text: String,
    limit: usize,
}

impl Write for Markdown {
    fn write_str(&mut self, value: &str) -> fmt::Result {
        if value.len() > self.limit - self.text.len() {
            return Err(fmt::Error);
        }
        self.text.push_str(value);
        Ok(())
    }
}

impl Markdown {
    fn block(&mut self, write: impl FnOnce(&mut Self) -> fmt::Result) -> fmt::Result {
        let start = self.text.len();
        if write(self).is_err() {
            self.text.truncate(start);
            return Err(fmt::Error);
        }
        Ok(())
    }
}

impl fmt::Display for Label<'_> {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        out.write_str("<code>")?;
        let mut start = 0;
        for (index, ch) in self.0.char_indices() {
            // Alphanumerics form plain text; punctuation is encoded before the
            // GFM parser can interpret a mention, URL, fence or HTML token.
            if ch.is_alphanumeric() || matches!(ch, '-' | ' ') {
                continue;
            }
            out.write_str(&self.0[start..index])?;
            if ch.is_whitespace()
                || ch.is_control()
                || matches!(ch, '\u{061c}' | '\u{200e}'..='\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
            {
                out.write_str(" ")?;
            } else {
                write!(out, "&#x{:x};", u32::from(ch))?;
            }
            start = index + ch.len_utf8();
        }
        out.write_str(&self.0[start..])?;
        out.write_str("</code>")
    }
}

fn project_url<'a>(origin: &'a ForestOrigin, project: ProjectRef<'a>) -> Link<'a> {
    let ProjectRef {
        organisation: ForestId(org),
        project: ForestId(project),
    } = project;
    // Capture only the underlying strings; writing the link consumes no extra buffer.
    Link {
        origin: &origin.0,
        org,
        project,
        release: None,
    }
}

struct Link<'a> {
    origin: &'a str,
    org: &'a str,
    project: &'a str,
    release: Option<&'a str>,
}

impl fmt::Display for Link<'_> {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            out,
            "{}/orgs/{}/projects/{}",
            self.origin, self.org, self.project
        )?;
        if let Some(release) = self.release {
            write!(out, "/releases/{release}")?;
        }
        Ok(())
    }
}

fn release_url<'a>(origin: &'a ForestOrigin, stage: &StageProgress<'a>) -> Link<'a> {
    Link {
        release: Some(stage.release.0),
        ..project_url(origin, stage.scope.project)
    }
}

fn check_outcome(rollout: &Rollout<'_>) -> (&'static str, CheckState) {
    use CheckState::{Completed, InProgress};
    match rollout {
        Rollout::Open { state, .. } => (
            match state {
                PreviewState::Pending => "Preview pending",
                PreviewState::Ready => "Preview ready",
                PreviewState::Failed => "Preview failed",
                PreviewState::Unavailable => "Preview unavailable",
                PreviewState::Stale => "Preview stale",
            },
            InProgress,
        ),
        Rollout::Merged { state, .. } => match state {
            MergeState::AwaitingRelease => ("Waiting for the merge release", InProgress),
            MergeState::Planning => ("Planning rollout", InProgress),
            MergeState::WaitingForApproval => ("Waiting for approval", InProgress),
            MergeState::Approved => ("Approved", InProgress),
            MergeState::Rejected => ("Plan rejected", Completed(CheckConclusion::Failure)),
            MergeState::Superseded => ("Rollout superseded", Completed(CheckConclusion::Cancelled)),
            MergeState::Stale => ("Plan stale", InProgress),
            MergeState::Applying => ("Deploying", InProgress),
            MergeState::Succeeded => ("Deployed", Completed(CheckConclusion::Success)),
            MergeState::Failed => ("Rollout failed", Completed(CheckConclusion::Failure)),
            MergeState::NoRollout => ("No rollout", Completed(CheckConclusion::Neutral)),
            MergeState::Cancelled => ("Rollout cancelled", Completed(CheckConclusion::Cancelled)),
        },
        Rollout::ClosedUnmerged => (
            "Closed without merging",
            Completed(CheckConclusion::Cancelled),
        ),
    }
}

fn render_facts(
    out: &mut Markdown,
    origin: &ForestOrigin,
    target: &PrTarget,
    route: Option<&RouteComparison<'_>>,
    rollout: &Rollout<'_>,
    title: &str,
) -> fmt::Result {
    if let Some(route) = route {
        routes::comparison(out, target, route, title)?;
    } else {
        writeln!(out, "**{title}**\n\nHead: {}", Label(target.head_sha()))?;
    }
    match rollout {
        Rollout::Open { plans: [], .. } => return Ok(()),
        Rollout::Open { plans, .. } => plans::previews(out, plans)?,
        Rollout::Merged {
            merge_sha, stages, ..
        } => progress::merged(out, origin, merge_sha, stages)?,
        Rollout::ClosedUnmerged => {}
    }
    plans::details(out, rollout)
}

fn project_scope(
    out: &mut Markdown,
    project: ProjectRef<'_>,
    environment: Option<Label<'_>>,
) -> fmt::Result {
    write!(
        out,
        "- Project: {}/{}",
        Label(project.organisation.0),
        Label(project.project.0)
    )?;
    if let Some(environment) = environment {
        write!(out, " · Environment: {environment}")?;
    }
    Ok(())
}

fn scope(out: &mut Markdown, scope: Scope<'_>) -> fmt::Result {
    project_scope(out, scope.project, Some(scope.environment))?;
    write!(out, " · Destination: {}", scope.destination)?;
    if let Some(root) = scope.root {
        write!(out, " · Root: {root}")?;
    }
    writeln!(out)
}

fn labels(out: &mut Markdown, labels: &[Label<'_>]) -> fmt::Result {
    if labels.is_empty() {
        return out.write_str("none listed");
    }
    for (index, label) in labels.iter().enumerate() {
        if index != 0 {
            out.write_str(", ")?;
        }
        write!(out, "{label}")?;
    }
    Ok(())
}
