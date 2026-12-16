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
const RERUN: &str = "\nTo plan again, use **Re-run** on the Forest check.\n";

pub(super) fn render<'target>(
    target: &'target PrTarget,
    view: &AnnotationView<'_>,
) -> Result<RenderedAnnotation<'target>, RenderError> {
    let marker = target.comment_marker();
    let mut check_name_override = None;
    let mut validation_notice = None;
    let mut phase = CheckPhase::Other;
    let mut details_url = None;
    let mut previous = None;
    let mut image = None;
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
            image = origin.pipeline_image(target, rollout, title);
            (phase, details_url) = check_link(origin, rollout);
            let mut out = Markdown {
                text: format!("**{title}**"),
                limit: MAX_BYTES - marker.len() - 1 - TRUNCATED.len() - "\n</details>\n".len(),
            };
            // A preview can finish after the final check is sealed. Keep it
            // on the mutable comment only, with an independent budget, so a
            // retry can still match that check and repair a failed comment.
            if matches!(rollout, Rollout::Merged { .. }) {
                out.limit -= 14 * 1024;
            }
            answer(&mut out, origin, *project, rollout).map_err(|_| RenderError::OutputLimit)?;
            if let Rollout::Merged {
                preview: Some(plan),
                ..
            } = rollout
            {
                previous = Some((out.text.len(), origin, plan));
            }
            out.write_str("\n<details>\n<summary>Debug</summary>\n\n")
                .map_err(|_| RenderError::OutputLimit)?;
            if debug(&mut out, target, route.as_ref(), rollout).is_err() {
                out.text.push_str(TRUNCATED);
            }
            out.text.push_str("\n</details>\n");
            (title, state, out.text)
        }
    };
    // Keep the 32 KiB check projection byte-stable across image upgrades.
    // Even a full preview plus its bounded image stays below GitHub's 64 KiB.
    let mut comment_body = marker;
    comment_body.reserve(
        1 + check_summary.len()
            + image.as_ref().map_or(0, String::len)
            + validation_notice.map_or(0, |notice| notice.len() + 2),
    );
    comment_body.push('\n');
    if let Some(image) = image {
        comment_body.push_str(&image);
    }
    if let Some((at, origin, plan)) = previous {
        let (answer, debug) = check_summary.split_at(at);
        comment_body.push_str(answer);
        let mut out = Markdown {
            text: comment_body,
            limit: MAX_BYTES - debug.len(),
        };
        plans::previous(&mut out, origin, plan).map_err(|_| RenderError::OutputLimit)?;
        comment_body = out.text;
        comment_body.push_str(debug);
    } else {
        comment_body.push_str(&check_summary);
    }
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
        phase,
        details_url,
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
        origin: &origin.url,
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

fn check_link(origin: &ForestOrigin, rollout: &Rollout<'_>) -> (CheckPhase, Option<String>) {
    match rollout {
        Rollout::Open { plans, .. } => (
            CheckPhase::Preview,
            plans
                .first()
                .map(|plan| plans::run(origin, plan).to_string()),
        ),
        Rollout::Merged { stages, .. } => (
            CheckPhase::Merged,
            stages
                .first()
                .map(|stage| release_url(origin, stage).to_string()),
        ),
        Rollout::Released {
            project, release, ..
        } => (
            CheckPhase::Merged,
            Some(
                Link {
                    release: Some(release.0),
                    ..project_url(origin, *project)
                }
                .to_string(),
            ),
        ),
        Rollout::ClosedUnmerged => (CheckPhase::Other, None),
    }
}

fn check_outcome(rollout: &Rollout<'_>) -> (&'static str, CheckState) {
    use CheckState::{Completed, InProgress};
    match rollout {
        Rollout::Open { state, .. } => match state {
            PreviewState::Pending => ("Preview pending", InProgress),
            PreviewState::Ready => ("Preview ready", Completed(CheckConclusion::Success)),
            PreviewState::Failed => ("Preview failed", Completed(CheckConclusion::Failure)),
            PreviewState::Unavailable => {
                ("Preview unavailable", Completed(CheckConclusion::Neutral))
            }
            PreviewState::Stale => ("Preview stale", Completed(CheckConclusion::Neutral)),
        },
        Rollout::Merged { state, .. } | Rollout::Released { state, .. } => merged_outcome(*state),
        Rollout::ClosedUnmerged => (
            "Closed without merging",
            Completed(CheckConclusion::Cancelled),
        ),
    }
}

pub(super) fn release_check(
    origin: &ForestOrigin,
    project: ProjectRef<'_>,
    release: ForestId<'_>,
    state: MergeState,
    stages: &[ReleaseStage<'_>],
) -> Result<ReleaseCheck, RenderError> {
    let (title, check) = merged_outcome(state);
    let mut out = Markdown {
        text: format!("**{title}**"),
        limit: MAX_BYTES,
    };
    progress::released(&mut out, origin, project, release, stages)
        .map_err(|_| RenderError::OutputLimit)?;
    Ok(ReleaseCheck {
        title,
        state: check,
        waiting_for_approval: state == MergeState::WaitingForApproval,
        summary: out.text,
        details_url: release_link(origin, project, release),
    })
}

pub(super) fn release_link(
    origin: &ForestOrigin,
    project: ProjectRef<'_>,
    release: ForestId<'_>,
) -> String {
    Link {
        release: Some(release.0),
        ..project_url(origin, project)
    }
    .to_string()
}

fn merged_outcome(state: MergeState) -> (&'static str, CheckState) {
    use CheckState::{Completed, InProgress};
    {
        {
            match state {
                MergeState::AwaitingRelease => ("Waiting for the merge release", InProgress),
                MergeState::Planning => ("Planning rollout", InProgress),
                MergeState::WaitingForApproval => ("Waiting for approval", InProgress),
                MergeState::Approved => ("Approved", InProgress),
                MergeState::Rejected => ("Plan rejected", Completed(CheckConclusion::Failure)),
                MergeState::Superseded => {
                    ("Rollout superseded", Completed(CheckConclusion::Cancelled))
                }
                MergeState::Stale => ("Plan stale", InProgress),
                MergeState::Applying => ("Deploying", InProgress),
                MergeState::Finalizing => ("Waiting for deployment result", InProgress),
                MergeState::Succeeded => ("Deployed", Completed(CheckConclusion::Success)),
                MergeState::Failed => ("Rollout failed", Completed(CheckConclusion::Failure)),
                MergeState::NoRollout => ("No rollout", Completed(CheckConclusion::Neutral)),
                MergeState::Cancelled => {
                    ("Rollout cancelled", Completed(CheckConclusion::Cancelled))
                }
            }
        }
    }
}

fn answer(
    out: &mut Markdown,
    origin: &ForestOrigin,
    project: ProjectRef<'_>,
    rollout: &Rollout<'_>,
) -> fmt::Result {
    // Reserve room for two bounded links, the omission notice and Debug header.
    let limit = out.limit;
    out.limit -= 2048;
    let result = match rollout {
        Rollout::Open { plans, .. } if !plans.is_empty() => {
            out.write_str(" · Plan only\n\n")?;
            let rendered = plans::render(out, origin, plans, true).map_err(Some);
            if rendered.is_ok() {
                let _ = out.block(|out| out.write_str(RERUN));
            }
            rendered
        }
        Rollout::Merged { stages, plans, .. } => {
            progress::link(out, origin, project, stages)?;
            if !plans.is_empty() {
                out.write_str("Release plan\n\n")?;
            }
            plans::render(out, origin, plans, false).map_err(Some)
        }
        Rollout::Released {
            project,
            release,
            stages,
            plans,
            ..
        } => {
            progress::released(out, origin, *project, *release, stages)?;
            if !plans.is_empty() {
                out.write_str("\nRelease plan\n\n")?;
            }
            plans::render(out, origin, plans, false).map_err(Some)
        }
        _ => {
            writeln!(out, " · [View in Forest]({})", project_url(origin, project))?;
            Ok(())
        }
    };
    out.limit = limit;
    if let Err(skipped) = result {
        out.write_str(TRUNCATED)?;
        if let Some(plan) = skipped
            && matches!(plan.plan, PlanView::Ready(_))
            && plan.diff.is_some()
        {
            writeln!(
                out,
                "Truncated — [full plan in Forest]({}#logs)",
                plans::run(origin, plan)
            )?;
        }
        writeln!(out, "[View in Forest]({})", project_url(origin, project))?;
    }
    Ok(())
}

fn debug(
    out: &mut Markdown,
    target: &PrTarget,
    route: Option<&RouteComparison<'_>>,
    rollout: &Rollout<'_>,
) -> fmt::Result {
    if let Rollout::Merged {
        merge_sha, stages, ..
    } = rollout
    {
        writeln!(out, "Merge commit: {}\n", Label(merge_sha.as_str()))?;
        progress::details(out, stages)?;
    }
    if let Rollout::Released {
        merge_sha, stages, ..
    } = rollout
    {
        writeln!(out, "Merge commit: {}\n", Label(merge_sha.as_str()))?;
        progress::released_details(out, stages)?;
    }
    if let Some(route) = route {
        routes::comparison(out, target, route)
    } else {
        writeln!(out, "Head: {}", Label(target.head_sha()))
    }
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
