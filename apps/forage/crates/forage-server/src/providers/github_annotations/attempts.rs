//! GitHub is the durable record of check attempts. Only a signed request for
//! the current preview ID can repeat that result. A redelivery names an older
//! ID after the POST; subsequent merge updates follow the highest attempt.

use super::{CheckOutput, CheckPhase, CheckRun, GitHubAnnotationError, NonZeroU64};

pub(super) enum Action {
    Create,
    Update(NonZeroU64),
    Unchanged(NonZeroU64),
}

fn attempt(external: &str, base: &str) -> Option<u64> {
    let suffix = external.strip_prefix(base)?;
    if suffix.is_empty() {
        return Some(0);
    }
    let number = suffix.strip_prefix("/attempt/")?;
    if number.starts_with('0') || !number.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    number.parse().ok()
}

pub(super) fn consider(
    latest: &mut Option<(u64, CheckRun)>,
    run: CheckRun,
    app: NonZeroU64,
    head: &str,
    base: &str,
) -> Result<(), GitHubAnnotationError> {
    if run.app.as_ref().map(|a| a.id) != Some(app) || run.head_sha != head {
        return Ok(());
    }
    let Some(n) = run.external_id.as_deref().and_then(|id| attempt(id, base)) else {
        return Ok(());
    };
    if let Some((current, _)) = latest {
        if *current == n {
            return Err(GitHubAnnotationError::InvalidResponse);
        }
        if *current > n {
            return Ok(());
        }
    }
    *latest = Some((n, run));
    Ok(())
}

pub(super) fn select(
    found: Option<(u64, CheckRun)>,
    external: &mut String,
    desired: &CheckOutput<'_>,
    phase: CheckPhase,
    rerun: Option<NonZeroU64>,
) -> Result<Action, GitHubAnnotationError> {
    let Some((n, mut run)) = found else {
        return Ok(Action::Create);
    };
    if run.status == "completed" {
        if phase == CheckPhase::Preview && run.next_preview(desired, rerun) {
            let next = n
                .checked_add(1)
                .ok_or(GitHubAnnotationError::InvalidResponse)?;
            external.push_str(&format!("/attempt/{next}"));
            return Ok(Action::Create);
        }
    } else if !matches!(
        run.status.as_str(),
        "queued" | "in_progress" | "waiting" | "pending" | "requested"
    ) || run.conclusion.is_some()
    {
        return Err(GitHubAnnotationError::InvalidResponse);
    }
    if run.matches_output(desired) {
        return Ok(Action::Unchanged(run.id));
    }
    if run.status == "completed" && (phase != CheckPhase::Merged || !run.can_follow_merge()) {
        return Err(GitHubAnnotationError::CompletedCheck);
    }
    *external = run
        .external_id
        .take()
        .ok_or(GitHubAnnotationError::InvalidResponse)?;
    Ok(Action::Update(run.id))
}

impl CheckRun {
    fn title(&self) -> Option<&str> {
        self.output.as_ref()?.title.as_deref()
    }

    fn terminal_preview(&self) -> bool {
        matches!(
            (self.title(), self.conclusion.as_deref()),
            (Some("Preview ready"), Some("success"))
                | (Some("Preview failed"), Some("failure"))
                | (
                    Some("Preview stale" | "Preview unavailable"),
                    Some("neutral")
                )
        )
    }

    fn next_preview(&self, desired: &CheckOutput<'_>, rerun: Option<NonZeroU64>) -> bool {
        // A base move can produce a new preview run on an unchanged PR head.
        self.terminal_preview()
            && (rerun == Some(self.id)
                || self.details_url.as_deref() != desired.details_url
                || (self.title() != Some(desired.output.title)
                    && (self.title() == Some("Preview stale")
                        || desired.output.title == "Preview stale")))
    }

    fn can_follow_merge(&self) -> bool {
        self.terminal_preview()
            || (self.conclusion.as_deref() == Some("neutral")
                && matches!(
                    self.title(),
                    Some(
                        "Waiting for the merge release"
                            | "Planning rollout"
                            | "Waiting for approval"
                            | "Approved"
                            | "Plan stale"
                            | "Deploying"
                            | "Waiting for deployment result"
                    )
                ))
    }
}
