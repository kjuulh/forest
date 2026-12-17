#[cfg(test)]
mod tests;

use std::collections::{BTreeMap, HashMap};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use forage_core::integrations::github_pr::{
    AnnotationView, CheckConclusion, CheckState, CommitSha, ForestId, ForestOrigin, Label,
    MergeState, PlanView, PrTarget, PreviewPlan, PreviewState, ProjectRef, ReleaseCheck,
    ReleaseStage, RenderError, RenderedAnnotation, RepositoryTarget, Rollout, Scope, StageStatus,
    release_link, render, render_release_check,
};
use forage_core::integrations::{
    Integration, IntegrationConfig, IntegrationStore, IntegrationType,
};
use forage_core::platform::ReleaseIntentState;
use forage_grpc::{Artifact, Destination, OrgEvent};
use forest_plan_summary::{preview::PreviewDiff, read_opaque_worker_summary};
use futures_util::future::BoxFuture;
use notmad::{Component, ComponentInfo, MadError};
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;

use super::release::{
    MARKER_KEY, PLAN_DIFF_KEY, PLAN_FAILURE_KEY, PLAN_RESULTS_KEY, PLAN_STATE_KEY,
    PLAN_SUMMARY_KEY, plan_outcome, saved_step,
};
use super::route::{PREVIEW, Route};
use super::wire::{annotation_pr_number, matching_ref, native_proposal};
use crate::durable_subscription::{DurableSubscription, run_reconnecting};
use crate::forest_client::GrpcForestClient;
use crate::providers::GitHubApp;
use crate::providers::github_annotations::pr_inputs::native::PreparedPreviewPull;
use crate::providers::github_annotations::{CommitCheck, CommitDeployment, GitHubAnnotationError};

const SUBSCRIPTION: DurableSubscription = DurableSubscription {
    name: "forage-github-pr-rollout-v1",
    resource_types: &["approval", "github_pr_observation", "pipeline", "release"],
    from_latest: true,
};
const GENERATION: u64 = 1;
const ORGANISATIONS_INTERVAL: Duration = Duration::from_secs(60);
const MAX_ATTEMPTS: u32 = 8;
const MERGED_CACHE: usize = 512;
const DEPLOYMENTS_RETRY: Duration = Duration::from_secs(3600);

pub(crate) struct Publisher {
    origin: ForestOrigin,
    github: Arc<GitHubApp>,
    integrations: Arc<dyn IntegrationStore>,
    forest: Arc<GrpcForestClient>,
    db: sqlx::PgPool,
    merged: Mutex<HashMap<(u64, String), (u64, CommitSha)>>,
    repositories: Mutex<HashMap<String, RepositoryTarget>>,
    deployments_refused: Mutex<HashMap<u64, Instant>>,
    provider_not_before: Mutex<Option<Instant>>,
    failing: Mutex<HashMap<String, (i64, u32)>>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
struct PreviewScope<'a> {
    environment: &'a str,
    destination: &'a str,
}

impl<'a> From<&'a Route<'_>> for PreviewScope<'a> {
    fn from(route: &'a Route<'_>) -> Self {
        Self {
            environment: route.environment,
            destination: route.destination,
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
enum Wake<'a> {
    Intent(&'a str),
    Preview {
        number: u64,
        scope: PreviewScope<'a>,
        annotation_id: Option<&'a str>,
    },
}

fn wake(event: &OrgEvent) -> Option<Wake<'_>> {
    if event.project.is_empty() {
        return None;
    }
    fn intent(id: &str) -> Option<Wake<'_>> {
        (!id.is_empty()).then_some(Wake::Intent(id))
    }
    match (event.resource_type.as_str(), event.action.as_str()) {
        ("release" | "pipeline", _) => intent(&event.resource_id),
        ("approval", _) => intent(event.metadata.get("intent_id")?),
        ("github_pr_observation", "preview_plan_updated") => Some(Wake::Preview {
            number: event.resource_id.parse().ok().filter(|n| *n != 0)?,
            scope: PreviewScope {
                environment: event.metadata.get("environment")?,
                destination: event.metadata.get("destination")?,
            },
            annotation_id: event.metadata.get("annotation_id").map(String::as_str),
        }),
        _ => None,
    }
}

#[derive(Clone, Copy)]
struct PreviewProject<'a> {
    organisation: &'a str,
    name: &'a str,
}

impl<'a> PreviewProject<'a> {
    fn reference(self) -> Result<ProjectRef<'a>, RenderError> {
        Ok(ProjectRef {
            organisation: ForestId::new(self.organisation)?,
            project: ForestId::new(self.name)?,
        })
    }
}

struct Proposal<'a> {
    annotation: &'a Artifact,
    number: u64,
    candidate: CommitSha,
    repo_url: &'a str,
}

fn proposal<'a>(project: PreviewProject<'_>, annotation: &'a Artifact) -> Option<Proposal<'a>> {
    if annotation.metadata.get(MARKER_KEY).map(String::as_str) != Some("proposed")
        || source_type(annotation) != Some(PREVIEW)
        || !annotation
            .project
            .as_ref()
            .is_some_and(|p| p.organisation == project.organisation && p.project == project.name)
    {
        return None;
    }
    let reference = annotation.r#ref.as_ref()?;
    Some(Proposal {
        annotation,
        number: annotation_pr_number(annotation)?,
        candidate: CommitSha::parse(&reference.commit_sha).ok()?,
        repo_url: reference.repo_url.as_deref()?,
    })
}

fn source_type(annotation: &Artifact) -> Option<&str> {
    annotation.source.as_ref()?.source_type.as_deref()
}

fn preview_event_proposal<'a>(
    project: PreviewProject<'_>,
    annotations: &'a [Artifact],
    annotation_id: &str,
    number: u64,
) -> Option<Proposal<'a>> {
    let annotation = annotations.iter().find(|a| a.id == annotation_id)?;
    proposal(project, annotation).filter(|proposal| proposal.number == number)
}

fn current_proposal(proposal: &Proposal<'_>, head: CommitSha, merge: Option<CommitSha>) -> bool {
    merge == Some(proposal.candidate)
        || (!native_proposal(proposal.annotation) && proposal.candidate == head)
}

/// A PR number is scoped to its repository; annotations may use different URL spellings.
fn same_pull(web_base: &str, a: &Proposal<'_>, b: &Proposal<'_>) -> bool {
    a.number == b.number
        && proposal_repository(web_base, a).is_some_and(|(owner, name)| {
            proposal_repository(web_base, b)
                .is_some_and(|(o, n)| owner.eq_ignore_ascii_case(o) && name.eq_ignore_ascii_case(n))
        })
}

/// Forest returns annotations newest first. An annotation without a plan for
/// a destination must not replace another annotation's plan for that destination.
fn latest_preview_plans<'a>(
    project: PreviewProject<'_>,
    candidates: impl IntoIterator<Item = Proposal<'a>>,
    intents: &'a [ReleaseIntentState],
    hint: Option<(&str, PreviewScope<'a>)>,
    allows: impl Fn(&Proposal<'_>, PreviewScope<'_>) -> bool,
) -> BTreeMap<PreviewScope<'a>, &'a Artifact> {
    let mut plans = BTreeMap::new();
    for candidate in candidates {
        let hint = hint
            .filter(|(id, _)| *id == candidate.annotation.id)
            .map(|(_, scope)| scope);
        let mut scopes = preview_scopes(project, &candidate, intents, hint);
        // Only a legacy result event can attribute an old scalar when the
        // annotation covers more than one destination.
        if scopes.len() > 1
            && candidate.annotation.metadata.contains_key(PLAN_STATE_KEY)
            && !candidate.annotation.metadata.contains_key(PLAN_RESULTS_KEY)
        {
            scopes.retain(|scope| hint == Some(*scope));
        }
        for scope in scopes {
            if allows(&candidate, scope) {
                plans.entry(scope).or_insert(candidate.annotation);
            }
        }
    }
    plans
}

fn preview_scopes<'a>(
    project: PreviewProject<'_>,
    proposed: &Proposal<'_>,
    intents: &'a [ReleaseIntentState],
    hint: Option<PreviewScope<'a>>,
) -> Vec<PreviewScope<'a>> {
    let mut scopes = Vec::new();
    if let Some(intent) = newest_run(project.name, proposed.annotation, intents) {
        scopes.extend(intent.steps.iter().map(|step| PreviewScope {
            environment: &step.environment,
            destination: &step.destination_name,
        }));
    }
    scopes.extend(hint);
    scopes.sort_unstable();
    scopes.dedup();
    scopes
}

fn proposal_repository<'a>(web_base: &str, proposed: &Proposal<'a>) -> Option<(&'a str, &'a str)> {
    // The native producer uses this canonical URL in its reference. Its
    // configured repository ID and installation still govern publication.
    let web_base = if native_proposal(proposed.annotation) {
        "https://github.com"
    } else {
        web_base
    };
    repository_name(web_base, proposed.repo_url)
}

fn repository_name<'a>(web_base: &str, url: &'a str) -> Option<(&'a str, &'a str)> {
    let host = web_base
        .split_once("://")
        .map_or(web_base, |(_, host)| host);
    let path = url
        .strip_prefix(web_base)
        .and_then(|rest| rest.strip_prefix('/'))
        .or_else(|| {
            url.strip_prefix("git@")
                .or_else(|| url.strip_prefix("ssh://git@"))?
                .strip_prefix(host)?
                .strip_prefix([':', '/'])
        })?;
    let path = path.strip_suffix('/').unwrap_or(path);
    let (owner, name) = path.strip_suffix(".git").unwrap_or(path).split_once('/')?;
    let segment = |value: &str| {
        !value.is_empty()
            && value.len() <= 100
            && !matches!(value, "." | "..")
            && value
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
    };
    (segment(owner) && segment(name)).then_some((owner, name))
}

fn enabled_installation(
    integrations: &[Integration],
    owner: &str,
    configured: Option<i64>,
) -> Option<i64> {
    let mut matching = integrations
        .iter()
        .filter(|i| i.enabled)
        .filter_map(|i| match &i.config {
            IntegrationConfig::GitHub {
                installation_id,
                suspended: false,
                account_login,
                ..
            } if account_login.eq_ignore_ascii_case(owner)
                && configured.is_none_or(|id| id == *installation_id) =>
            {
                Some(*installation_id)
            }
            _ => None,
        });
    let installation = matching.next()?;
    matching
        .all(|id| id == installation)
        .then_some(installation)
}

fn configured_routes<'a>(
    destinations: &'a [Destination],
    integrations: &'a [Integration],
    project: PreviewProject<'a>,
) -> impl Iterator<Item = Route<'a>> + 'a {
    destinations
        .iter()
        .filter_map(move |destination| {
            Route::configured(destination, project.organisation, |owner, configured| {
                enabled_installation(integrations, owner, configured)
            })
        })
        .filter(move |route| route.project_name() == project.name)
}

fn stage_status(status: &str, approval: Option<&str>) -> StageStatus {
    match (approval, status) {
        (Some("REJECTED"), _) => StageStatus::Rejected,
        (_, "SUPERSEDED") => StageStatus::Superseded,
        (_, "FAILED" | "TIMED_OUT") => StageStatus::Failed,
        (_, "CANCELLED") => StageStatus::Cancelled,
        (Some("AWAITING_APPROVAL"), _) => StageStatus::WaitingForApproval,
        (_, "SUCCEEDED") => StageStatus::Succeeded,
        (_, "SKIPPED") => StageStatus::Skipped,
        (_, "PENDING" | "QUEUED" | "ASSIGNED") => StageStatus::Pending,
        _ => StageStatus::Running,
    }
}

/// A check completes once: a failed stage must not seal it while another is still moving.
fn release_state(stages: &[StageStatus]) -> MergeState {
    use StageStatus::*;
    let any = |wanted| stages.contains(&wanted);
    if any(WaitingForApproval) {
        MergeState::WaitingForApproval
    } else if any(Running) {
        MergeState::Applying
    } else if any(Rejected) {
        MergeState::Rejected
    } else if any(Superseded) {
        MergeState::Superseded
    } else if any(Failed) {
        MergeState::Failed
    } else if any(Cancelled) {
        MergeState::Cancelled
    } else if stages.iter().all(|s| matches!(s, Succeeded | Skipped)) {
        MergeState::Succeeded
    } else {
        MergeState::Applying
    }
}

/// `None` while Forest has not started anything for this release.
/// The stages of the newest run of this release, each with its environment,
/// or its destination steps when it runs without a pipeline. An earlier run
/// of the same artifact no longer decides what the commit shows.
fn commit_stages<'a>(
    project: &str,
    released: &Artifact,
    intents: &'a [ReleaseIntentState],
) -> anyhow::Result<Vec<(&'a str, ReleaseStage<'a>)>> {
    let Some(intent) = newest_run(project, released, intents) else {
        return Ok(Vec::new());
    };
    let id = Label::new(&intent.release_intent_id)?;
    let mut stages = Vec::new();
    for stage in &intent.stages {
        let Some(environment) = stage.environment.as_deref() else {
            continue;
        };
        stages.push((
            environment,
            ReleaseStage {
                name: Label::new(&stage.stage_id)?,
                environment: Some(Label::new(environment)?),
                status: stage_status(&stage.status, stage.approval_status.as_deref()),
                approval_reason: stage
                    .approval_reason
                    .as_deref()
                    .map(Label::new)
                    .transpose()?,
                intent: id,
            },
        ));
    }
    if intent.stages.is_empty() {
        for step in &intent.steps {
            stages.push((
                step.environment.as_str(),
                ReleaseStage {
                    name: Label::new(&step.destination_name)?,
                    environment: Some(Label::new(&step.environment)?),
                    status: stage_status(&step.status, None),
                    approval_reason: None,
                    intent: id,
                },
            ));
        }
    }
    Ok(stages)
}

fn newest_run<'a>(
    project: &str,
    released: &Artifact,
    intents: &'a [ReleaseIntentState],
) -> Option<&'a ReleaseIntentState> {
    intents
        .iter()
        .filter(|i| i.project == project && i.artifact_id == released.artifact_id)
        .max_by(|a, b| a.created_at.cmp(&b.created_at))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Phase {
    Plan,
    Deploy,
}

impl Phase {
    fn name(self) -> &'static str {
        match self {
            Phase::Plan => "plan",
            Phase::Deploy => "deploy",
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
struct PhaseCheck<'a> {
    destination: &'a str,
    phase: Phase,
    status: StageStatus,
    superseded_by: Option<&'a str>,
}

fn superseded_reason(intent: &ReleaseIntentState) -> Option<&str> {
    fn named(reason: &Option<String>) -> Option<&str> {
        reason.as_deref().filter(|r| r.starts_with("superseded"))
    }
    intent
        .stages
        .iter()
        .filter(|stage| stage.status == "SUPERSEDED")
        .find_map(|stage| named(&stage.error_message))
        .or_else(|| {
            intent
                .steps
                .iter()
                .filter(|step| step.status == "SUPERSEDED")
                .find_map(|step| named(&step.error_message))
        })
}

/// A stage that has not started has no steps yet, so it borrows the
/// destinations of its environment's other stages.
fn phase_checks<'a>(
    project: &str,
    released: &Artifact,
    intents: &'a [ReleaseIntentState],
) -> Vec<PhaseCheck<'a>> {
    let Some(intent) = newest_run(project, released, intents) else {
        return Vec::new();
    };
    let superseded_by = superseded_reason(intent);
    let mut checks = Vec::new();
    if intent.stages.is_empty() {
        for step in &intent.steps {
            checks.push(PhaseCheck {
                destination: &step.destination_name,
                phase: Phase::Deploy,
                status: stage_status(&step.status, None),
                superseded_by,
            });
        }
        return checks;
    }
    for stage in &intent.stages {
        let phase = match stage.stage_type.as_str() {
            "plan" => Phase::Plan,
            "deploy" => Phase::Deploy,
            _ => continue,
        };
        let approval = stage.approval_status.as_deref();
        let decided = stage_status(&stage.status, approval);
        let own: Vec<_> = intent
            .steps
            .iter()
            .filter(|step| step.stage_id.as_ref() == Some(&stage.stage_id))
            .collect();
        if own.is_empty() {
            let Some(environment) = stage.environment.as_deref() else {
                continue;
            };
            let mut destinations: Vec<&str> = intent
                .steps
                .iter()
                .filter(|step| step.environment == environment)
                .map(|step| step.destination_name.as_str())
                .collect();
            destinations.sort_unstable();
            destinations.dedup();
            checks.extend(destinations.into_iter().map(|destination| PhaseCheck {
                destination,
                phase,
                status: decided,
                superseded_by,
            }));
            continue;
        }
        for step in own {
            let status = match (decided, stage_status(&step.status, None)) {
                (
                    StageStatus::WaitingForApproval
                    | StageStatus::Rejected
                    | StageStatus::Superseded,
                    _,
                ) => decided,
                (StageStatus::Running, StageStatus::Pending) => StageStatus::Running,
                (_, step) => step,
            };
            checks.push(PhaseCheck {
                destination: &step.destination_name,
                phase,
                status,
                superseded_by,
            });
        }
    }
    checks
}

fn phase_status(
    phase: Phase,
    status: StageStatus,
) -> (&'static str, &'static str, Option<&'static str>) {
    use StageStatus::*;
    let plan = phase == Phase::Plan;
    match status {
        Pending if plan => ("Plan queued", "queued", None),
        Pending => ("Deploy queued", "queued", None),
        Running if plan => ("Planning", "in_progress", None),
        Running => ("Deploying", "in_progress", None),
        WaitingForApproval => ("Waiting for approval", "completed", Some("action_required")),
        Succeeded if plan => ("Planned", "completed", Some("success")),
        Succeeded => ("Deployed", "completed", Some("success")),
        Skipped => ("Skipped", "completed", Some("neutral")),
        Failed if plan => ("Plan failed", "completed", Some("failure")),
        Failed => ("Deploy failed", "completed", Some("failure")),
        Rejected => ("Plan rejected", "completed", Some("failure")),
        Cancelled => ("Cancelled", "completed", Some("cancelled")),
        Superseded => ("Superseded", "completed", Some("neutral")),
    }
}

/// A check run's status and conclusion and a deployment's state for one
/// environment of a release.
fn commit_status(
    check: &ReleaseCheck,
    stages: &[StageStatus],
) -> (&'static str, Option<&'static str>, &'static str) {
    if check.waiting_for_approval {
        return ("completed", Some("action_required"), "pending");
    }
    match check.state {
        CheckState::InProgress if stages.iter().all(|s| *s == StageStatus::Pending) => {
            ("queued", None, "queued")
        }
        CheckState::InProgress => ("in_progress", None, "in_progress"),
        CheckState::Completed(CheckConclusion::Success) => {
            ("completed", Some("success"), "success")
        }
        CheckState::Completed(CheckConclusion::Failure) => {
            ("completed", Some("failure"), "failure")
        }
        CheckState::Completed(CheckConclusion::Neutral) => {
            ("completed", Some("neutral"), "inactive")
        }
        CheckState::Completed(CheckConclusion::Cancelled) => {
            ("completed", Some("cancelled"), "inactive")
        }
    }
}

fn render_released<'t>(
    origin: &ForestOrigin,
    organisation: &str,
    target: &'t PrTarget,
    merge: CommitSha,
    released: &Artifact,
    intents: &[ReleaseIntentState],
) -> anyhow::Result<Option<RenderedAnnotation<'t>>> {
    let Some(project) = released.project.as_ref().map(|p| p.project.as_str()) else {
        return Ok(None);
    };
    let mut stages = Vec::new();
    let mut saved = None;
    let mut planning = false;
    for intent in intents
        .iter()
        .filter(|i| i.project == project && i.artifact_id == released.artifact_id)
    {
        let id = Label::new(&intent.release_intent_id)?;
        saved = saved.or_else(|| saved_step(released, intent));
        for stage in &intent.stages {
            planning |= stage.stage_type == "plan" && stage.status == "RUNNING";
            stages.push(ReleaseStage {
                name: Label::new(&stage.stage_id)?,
                environment: stage.environment.as_deref().map(Label::new).transpose()?,
                status: stage_status(&stage.status, stage.approval_status.as_deref()),
                approval_reason: stage
                    .approval_reason
                    .as_deref()
                    .map(Label::new)
                    .transpose()?,
                intent: id,
            });
        }
        if intent.stages.is_empty() {
            for step in &intent.steps {
                stages.push(ReleaseStage {
                    name: Label::new(&step.destination_name)?,
                    environment: Some(Label::new(&step.environment)?),
                    status: stage_status(&step.status, None),
                    approval_reason: None,
                    intent: id,
                });
            }
        }
    }
    if stages.is_empty() {
        return Ok(None);
    }
    let statuses: Vec<StageStatus> = stages.iter().map(|s| s.status).collect();
    let project = ProjectRef {
        organisation: ForestId::new(organisation)?,
        project: ForestId::new(project)?,
    };
    let release = ForestId::new(&released.slug)?;
    let summary = saved.and_then(|_| {
        read_opaque_worker_summary(released.metadata.get(PLAN_SUMMARY_KEY)?.as_bytes()).ok()
    });
    let diff = summary
        .as_ref()
        .and_then(|_| PreviewDiff::read(released.metadata.get(PLAN_DIFF_KEY)?));
    let plan = match (saved, &summary) {
        (Some(step), Some(summary)) => Some(PreviewPlan {
            scope: Scope {
                project,
                environment: Label::new(&step.environment)?,
                destination: Label::new(&step.destination_name)?,
                root: Some(Label::new(".")?),
            },
            release,
            plan: PlanView::Ready(summary),
            diff: diff.as_ref(),
        }),
        _ => None,
    };
    let state = match release_state(&statuses) {
        MergeState::Applying if planning => MergeState::Planning,
        state => state,
    };
    Ok(Some(render(
        target,
        &AnnotationView::Trusted {
            origin,
            project,
            route: None,
            rollout: Rollout::Released {
                merge_sha: merge,
                state,
                project,
                release,
                stages: &stages,
                plans: plan.as_slice(),
            },
        },
    )?))
}

fn scoped_preview_results(annotation: &Artifact) -> Option<serde_json::Value> {
    annotation.metadata.get(PLAN_RESULTS_KEY).map(|json| {
        // Invalid or missing entries in the scoped map must not pick up a
        // scalar result from a different destination.
        serde_json::from_str(json).unwrap_or_default()
    })
}

struct PreviewOutput<'a> {
    scope: PreviewScope<'a>,
    state: Option<&'a str>,
    failure: Option<&'a str>,
    summary: Option<forest_plan_summary::PublicPlanSummary>,
    diff: Option<PreviewDiff>,
}

impl<'a> PreviewOutput<'a> {
    fn read(
        annotation: &'a Artifact,
        scoped: Option<&'a serde_json::Value>,
        scope: PreviewScope<'a>,
    ) -> Self {
        let field = |key: &str, legacy: &str| match scoped {
            Some(results) => results[scope.environment][scope.destination][key].as_str(),
            None => annotation.metadata.get(legacy).map(String::as_str),
        };
        Self {
            scope,
            state: field("state", PLAN_STATE_KEY),
            failure: field("failure", PLAN_FAILURE_KEY),
            summary: field("summary", PLAN_SUMMARY_KEY)
                .and_then(|value| read_opaque_worker_summary(value.as_bytes()).ok()),
            diff: field("diff", PLAN_DIFF_KEY).and_then(PreviewDiff::read),
        }
    }

    fn plan(
        &self,
        project: ProjectRef<'a>,
        release: ForestId<'a>,
    ) -> Result<(PreviewState, PreviewPlan<'_>), RenderError> {
        let (state, plan) = plan_outcome(self.state, self.failure, self.summary.as_ref());
        Ok((
            state,
            PreviewPlan {
                scope: Scope {
                    project,
                    environment: Label::new(self.scope.environment)?,
                    destination: Label::new(self.scope.destination)?,
                    root: Some(Label::new(".")?),
                },
                release,
                plan,
                diff: self.diff.as_ref(),
            },
        ))
    }
}

fn preview_state(plans: &[(PreviewState, PreviewPlan<'_>)]) -> PreviewState {
    // Don't seal the informational check while any destination is still planning.
    plans
        .iter()
        .map(|(state, _)| *state)
        .max_by_key(|state| match state {
            PreviewState::Pending => 4,
            PreviewState::Failed => 3,
            PreviewState::Unavailable => 2,
            PreviewState::Stale => 1,
            PreviewState::Ready => 0,
        })
        .unwrap_or(PreviewState::Ready)
}

fn render_proposal<'t>(
    origin: &ForestOrigin,
    project: ProjectRef<'_>,
    target: &'t PrTarget,
    plans: &[(PreviewState, PreviewPlan<'_>)],
) -> anyhow::Result<RenderedAnnotation<'t>> {
    let state = preview_state(plans);
    let buffer;
    let plans = if let [(_, plan)] = plans {
        std::slice::from_ref(plan)
    } else {
        buffer = plans.iter().map(|(_, plan)| *plan).collect::<Vec<_>>();
        &buffer
    };
    Ok(render(
        target,
        &AnnotationView::Trusted {
            origin,
            project,
            route: None,
            rollout: Rollout::Open { state, plans },
        },
    )?)
}

enum PreviewPull<'a> {
    Native { head: CommitSha, branch: &'a str },
    Prepared(PreparedPreviewPull),
}

impl PreviewPull<'_> {
    fn head(&self) -> CommitSha {
        match self {
            Self::Native { head, .. } => *head,
            Self::Prepared(pull) => pull.head,
        }
    }

    fn branch(&self) -> &str {
        match self {
            Self::Native { branch, .. } => branch,
            Self::Prepared(pull) => &pull.branch,
        }
    }
}

fn preview_gate_status(state: CheckState) -> (&'static str, Option<&'static str>) {
    match state {
        CheckState::InProgress => ("in_progress", None),
        CheckState::Completed(CheckConclusion::Success) => ("completed", Some("success")),
        // GitHub accepts neutral checks as passing, so an unavailable preview
        // cannot use the conclusion shown on the informational rollout check.
        CheckState::Completed(_) => ("completed", Some("failure")),
    }
}

impl Publisher {
    pub(crate) fn new(
        origin: ForestOrigin,
        github: Arc<GitHubApp>,
        integrations: Arc<dyn IntegrationStore>,
        forest: Arc<GrpcForestClient>,
        db: sqlx::PgPool,
    ) -> Self {
        Self {
            origin: origin.with_configured_pipeline_images(github.webhook_secret.as_bytes()),
            github,
            integrations,
            forest,
            db,
            merged: Mutex::default(),
            repositories: Mutex::default(),
            deployments_refused: Mutex::default(),
            provider_not_before: Mutex::default(),
            failing: Mutex::default(),
        }
    }

    pub(crate) fn pipeline_svg(&self, image: &str) -> Option<String> {
        self.origin.pipeline_svg(image)
    }

    fn token(&self) -> anyhow::Result<&str> {
        self.forest
            .service_account_key()
            .ok_or_else(|| anyhow::anyhow!("rollout publication requires a Forest service account"))
    }

    async fn binding_is_live(
        &self,
        organisation: &str,
        repository: &RepositoryTarget,
    ) -> anyhow::Result<bool> {
        let installation = repository.installation_id() as i64;
        let Some((bound, id)) = self
            .integrations
            .get_github_installation_binding(installation)
            .await?
        else {
            return Ok(false);
        };
        if bound != organisation {
            return Ok(false);
        }
        let integration = self.integrations.get_integration(&bound, &id).await?;
        Ok(integration.enabled
            && matches!(integration.config,
                IntegrationConfig::GitHub { installation_id, suspended: false, account_login, .. }
                    if installation_id == installation
                        && account_login.eq_ignore_ascii_case(repository.owner())))
    }

    async fn named_repository(
        &self,
        organisation: &str,
        url: &str,
    ) -> anyhow::Result<Option<RepositoryTarget>> {
        let Some((owner, name)) = repository_name(&self.github.web_base, url) else {
            return Ok(None);
        };
        let integrations = self.integrations.list_integrations(organisation).await?;
        let Some(installation) =
            enabled_installation(&integrations, owner, None).and_then(|id| u64::try_from(id).ok())
        else {
            return Ok(None);
        };
        let key = format!("{installation}/{owner}/{name}").to_ascii_lowercase();
        if let Some(known) = self
            .repositories
            .lock()
            .expect("repositories lock")
            .get(&key)
        {
            return Ok(Some(known.clone()));
        }
        let found = self
            .github
            .installation_repository(installation, owner, name)
            .await?;
        if let Some(found) = &found {
            let mut repositories = self.repositories.lock().expect("repositories lock");
            if repositories.len() >= MERGED_CACHE {
                repositories.clear();
            }
            repositories.insert(key, found.clone());
        }
        Ok(found)
    }

    async fn deliver(&self, organisation: &str, event: &OrgEvent) -> Result<(), String> {
        let Some(wake) = wake(event) else {
            return Ok(());
        };
        let wait = self
            .provider_not_before
            .lock()
            .expect("rollout rate-limit lock")
            .and_then(|at| at.checked_duration_since(Instant::now()));
        if let Some(wait) = wait {
            tokio::time::sleep(wait.min(Duration::from_secs(60))).await;
            return Err("GitHub budget has not reset".into());
        }
        let Err(error) = self.publish_event(organisation, &event.project, wake).await else {
            return Ok(());
        };
        if let Some(GitHubAnnotationError::RateLimited(limit)) = error.downcast_ref() {
            let now = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap_or_default()
                .as_secs();
            let delay = limit
                .reset_unix_seconds
                .map_or(0, |reset| reset.saturating_sub(now))
                .max(limit.retry_after_seconds.unwrap_or_default())
                .clamp(60, 3600);
            *self
                .provider_not_before
                .lock()
                .expect("rollout rate-limit lock") =
                Some(Instant::now() + Duration::from_secs(delay));
            return Err("GitHub rate limited rollout publication".into());
        }
        let attempts = {
            let mut failing = self.failing.lock().expect("rollout attempts lock");
            let failing = failing.entry(organisation.to_owned()).or_default();
            if failing.0 != event.sequence {
                *failing = (event.sequence, 0);
            }
            failing.1 += 1;
            failing.1
        };
        if permanent(&error) || attempts >= MAX_ATTEMPTS {
            tracing::warn!(
                org = %organisation,
                project = %event.project,
                sequence = event.sequence,
                attempts,
                error = %error,
                "skipped a GitHub rollout publication"
            );
            return Ok(());
        }
        Err("GitHub rollout publication deferred".into())
    }

    async fn publish_event(
        &self,
        organisation: &str,
        project: &str,
        wake: Wake<'_>,
    ) -> anyhow::Result<()> {
        let project = PreviewProject {
            organisation,
            name: project,
        };
        let annotations = self
            .forest
            .project_annotations(organisation, project.name)
            .await
            .map_err(anyhow::Error::msg)?;
        let id = match wake {
            Wake::Preview {
                number,
                scope,
                annotation_id,
            } => {
                let seed = if let Some(id) = annotation_id {
                    preview_event_proposal(project, &annotations, id, number)
                } else {
                    self.legacy_preview_proposal(project, &annotations, scope, number)
                        .await?
                };
                if let Some(seed) = seed {
                    self.publish_proposal(project, seed, Some(scope)).await?;
                }
                return Ok(());
            }
            Wake::Intent(id) => id,
        };
        let intents = self
            .forest
            .get_release_intent_states_for_notifications(self.token()?, organisation, project.name)
            .await
            .map_err(anyhow::Error::msg)?;
        let Some(intent) = intents
            .iter()
            .find(|i| i.release_intent_id == id && i.project == project.name)
        else {
            return Ok(());
        };
        for annotation in annotations
            .iter()
            .filter(|a| a.artifact_id == intent.artifact_id)
        {
            if let Some(seed) = proposal(project, annotation) {
                self.publish_proposal(project, seed, None).await?;
            } else if source_type(annotation) != Some(PREVIEW)
                && !annotation.metadata.contains_key(MARKER_KEY)
            {
                self.publish_release(organisation, &intents, annotation)
                    .await?;
            }
        }
        Ok(())
    }

    async fn legacy_preview_proposal<'a>(
        &self,
        project: PreviewProject<'_>,
        annotations: &'a [Artifact],
        scope: PreviewScope<'_>,
        number: u64,
    ) -> anyhow::Result<Option<Proposal<'a>>> {
        let destinations = self
            .forest
            .github_source_destinations(project.organisation)
            .await?;
        let installations = self
            .integrations
            .list_integrations(project.organisation)
            .await?;
        Ok(configured_routes(&destinations, &installations, project)
            .find(|route| PreviewScope::from(route) == scope)
            .and_then(|route| {
                annotations
                    .iter()
                    .filter(|a| native_proposal(a) && matching_ref(&route, a).is_some())
                    .filter_map(|a| proposal(project, a))
                    .find(|p| p.number == number)
            }))
    }

    async fn publish_proposal(
        &self,
        project: PreviewProject<'_>,
        seed: Proposal<'_>,
        hint: Option<PreviewScope<'_>>,
    ) -> anyhow::Result<()> {
        let destinations = self
            .forest
            .github_source_destinations(project.organisation)
            .await?;
        let installations = self
            .integrations
            .list_integrations(project.organisation)
            .await?;
        let routes: Vec<_> = configured_routes(&destinations, &installations, project).collect();
        let (repository, native_branch) = if native_proposal(seed.annotation) {
            let Some(route) = routes.iter().find(|route| {
                hint.is_none_or(|scope| PreviewScope::from(*route) == scope)
                    && matching_ref(route, seed.annotation).is_some()
            }) else {
                return Ok(());
            };
            (route.repository.clone(), Some(route.branch()))
        } else {
            let Some(repository) = self
                .named_repository(project.organisation, seed.repo_url)
                .await?
            else {
                return Ok(());
            };
            (repository, None)
        };
        if !self
            .binding_is_live(project.organisation, &repository)
            .await?
        {
            return Ok(());
        }
        let number = seed.number;
        let candidate = seed.candidate;
        let pull = if let Some(branch) = native_branch {
            let Some(head) = self
                .github
                .native_preview_head(&repository, number, branch, candidate)
                .await?
            else {
                return Ok(());
            };
            if !self
                .github
                .native_preview_has_head(&repository, candidate, head)
                .await?
            {
                return Ok(());
            }
            PreviewPull::Native { head, branch }
        } else {
            let Some(pull) = self
                .github
                .prepared_preview_pull(&repository, number, candidate)
                .await?
            else {
                return Ok(());
            };
            if !self
                .github
                .prepared_preview_has_parents(&repository, candidate, &pull)
                .await?
            {
                return Ok(());
            }
            PreviewPull::Prepared(pull)
        };
        let target = PrTarget::new(
            repository.clone(),
            number,
            pull.head().as_str().into(),
            GENERATION,
        )?
        .for_project(project.name)?;
        let _writer = self.lock_pull(&target).await?;
        // Reselect both revision and per-destination winner under the writer
        // lock. A stale upload can arrive later than the current GitHub head.
        let latest = self
            .forest
            .project_annotations(project.organisation, project.name)
            .await
            .map_err(anyhow::Error::msg)?;
        let intents = self
            .forest
            .get_release_intent_states_for_notifications(
                self.token()?,
                project.organisation,
                project.name,
            )
            .await
            .map_err(anyhow::Error::msg)?;
        let candidates: Vec<_> = latest
            .iter()
            .filter_map(|a| proposal(project, a))
            .filter(|p| same_pull(&self.github.web_base, &seed, p))
            .collect();
        let merge = match &pull {
            PreviewPull::Native { .. } => Some(candidate),
            PreviewPull::Prepared(pull) => match pull.test_merge {
                Some((merge, _)) if merge == candidate => Some(merge),
                Some((merge, _))
                    if candidates.iter().any(|p| p.candidate == merge)
                        && self
                            .github
                            .prepared_preview_has_parents(&repository, merge, pull)
                            .await? =>
                {
                    Some(merge)
                }
                _ => None,
            },
        };
        let winners = latest_preview_plans(
            project,
            candidates
                .into_iter()
                .filter(|p| current_proposal(p, pull.head(), merge)),
            &intents,
            hint.map(|scope| (seed.annotation.id.as_str(), scope)),
            |candidate, scope| {
                !native_proposal(candidate.annotation)
                    || routes.iter().any(|route| {
                        route.repository == repository
                            && route.branch() == pull.branch()
                            && PreviewScope::from(route) == scope
                            && matching_ref(route, candidate.annotation).is_some()
                    })
            },
        );
        if winners.is_empty() {
            return Ok(());
        }
        let open = || async {
            Ok(match &pull {
                PreviewPull::Native { head, branch } => {
                    self.github
                        .native_preview_head(&repository, number, branch, candidate)
                        .await?
                        == Some(*head)
                }
                PreviewPull::Prepared(pull) => self
                    .github
                    .prepared_preview_pull(&repository, number, candidate)
                    .await?
                    .is_some_and(|current| {
                        current.head == pull.head
                            && current.branch == pull.branch
                            && (merge.is_none() || current.test_merge == pull.test_merge)
                    }),
            })
        };
        let mut results = HashMap::new();
        for annotation in winners.values() {
            results
                .entry(annotation.id.as_str())
                .or_insert_with(|| scoped_preview_results(annotation));
        }
        let reference = project.reference()?;
        let outputs = winners
            .iter()
            .map(|(scope, annotation)| {
                PreviewOutput::read(annotation, results[annotation.id.as_str()].as_ref(), *scope)
            })
            .collect::<Vec<_>>();
        let plans = outputs
            .iter()
            .zip(winners.values())
            .map(|(output, a)| output.plan(reference, ForestId::new(&a.slug)?))
            .collect::<Result<Vec<_>, _>>()?;
        let rendered = render_proposal(&self.origin, reference, &target, &plans)?;
        let guard = || async {
            Ok(open().await?
                && self
                    .binding_is_live(project.organisation, &repository)
                    .await
                    .map_err(|_| GitHubAnnotationError::Transport)?)
        };

        let mut error = None;
        for (plan, scope) in plans.iter().zip(winners.keys()) {
            let gate_render;
            let gate = if plans.len() == 1 {
                &rendered
            } else {
                gate_render =
                    render_proposal(&self.origin, reference, &target, std::slice::from_ref(plan))?;
                &gate_render
            };
            let Some(details_url) = gate.details_url() else {
                continue;
            };
            let (status, conclusion) = preview_gate_status(gate.check_state());
            let branch = pull.branch();
            let destination = scope.destination;
            // Keep the ruleset check on the verified PR head even when the
            // plan used the synthetic test merge.
            let result = self
                .github
                .upsert_guarded_commit_check(
                    &repository,
                    pull.head(),
                    &CommitCheck {
                        name: &format!("Forest preview / {destination} ({branch})"),
                        external_id: &format!(
                            "forest/preview/{}/{destination}/{branch}/{number}",
                            project.organisation,
                        ),
                        status,
                        conclusion,
                        title: gate.check_title(),
                        summary: gate.check_summary(),
                        details_url,
                    },
                    guard,
                )
                .await;
            match result {
                Ok(()) => {}
                Err(GitHubAnnotationError::StalePublication) => return Ok(()),
                Err(rate @ GitHubAnnotationError::RateLimited(_)) => return Err(rate.into()),
                Err(next) => keep_publish_error(&mut error, next.into()),
            }
        }
        // The checks and sticky comment use different permissions: one
        // denied mutation must not suppress the other destinations or comment.
        if let Err(next) = self
            .publish(project.organisation, &target, &rendered, open)
            .await
        {
            keep_publish_error(&mut error, next);
        }
        error.map_or(Ok(()), Err)
    }

    async fn merged_pull(
        &self,
        repository: &RepositoryTarget,
        merge: CommitSha,
        branch: Option<&str>,
    ) -> Result<Option<(u64, CommitSha)>, GitHubAnnotationError> {
        let key = (repository.repository_id(), merge.as_str().to_owned());
        if let Some(known) = self.merged.lock().expect("merged pulls lock").get(&key) {
            return Ok(Some(*known));
        }
        let found = self
            .github
            .native_merged_pull(repository, merge, branch)
            .await?;
        if let Some(found) = found {
            let mut merged = self.merged.lock().expect("merged pulls lock");
            if merged.len() >= MERGED_CACHE {
                merged.clear();
            }
            merged.insert(key, found);
        }
        Ok(found)
    }

    async fn publish_release(
        &self,
        organisation: &str,
        intents: &[ReleaseIntentState],
        released: &Artifact,
    ) -> anyhow::Result<()> {
        let on_commit = self
            .publish_on_commit(organisation, intents, released)
            .await;
        let on_pull = self.publish_on_pull(organisation, intents, released).await;
        match (on_commit, on_pull) {
            // Report the one a retry can still change.
            (Err(commit), Err(pull)) if permanent(&commit) => Err(pull),
            (on_commit, on_pull) => on_commit.and(on_pull),
        }
    }

    /// A plan and a deploy check per destination on the released commit
    /// itself, and a GitHub deployment per environment, whether or not a pull
    /// request produced the commit.
    async fn publish_on_commit(
        &self,
        organisation: &str,
        intents: &[ReleaseIntentState],
        released: &Artifact,
    ) -> anyhow::Result<()> {
        let (Some(reference), Some(project)) = (&released.r#ref, &released.project) else {
            return Ok(());
        };
        let (Ok(sha), Some(url)) = (
            CommitSha::parse(&reference.commit_sha),
            reference.repo_url.as_deref(),
        ) else {
            return Ok(());
        };
        let stages = commit_stages(&project.project, released, intents)?;
        let checks = phase_checks(&project.project, released, intents);
        if stages.is_empty() && checks.is_empty() {
            return Ok(());
        }
        let Some(repository) = self.named_repository(organisation, url).await? else {
            return Ok(());
        };
        if !self.binding_is_live(organisation, &repository).await? {
            return Ok(());
        }
        let forest_project = ProjectRef {
            organisation: ForestId::new(organisation)?,
            project: ForestId::new(&project.project)?,
        };
        let release = ForestId::new(&released.slug)?;
        let mut environments: Vec<&str> = stages.iter().map(|(env, _)| *env).collect();
        environments.sort_unstable();
        environments.dedup();
        let _writer = self
            .lock(format!(
                "forage/github-release-commit/{}/{}/{}",
                repository.repository_id(),
                project.project,
                sha.as_str()
            ))
            .await?;
        let details_url = release_link(&self.origin, forest_project, release);
        let planned = newest_run(&project.project, released, intents).and_then(|intent| {
            let step = saved_step(released, intent)?;
            let summary =
                read_opaque_worker_summary(released.metadata.get(PLAN_SUMMARY_KEY)?.as_bytes())
                    .ok()?;
            Some((step.destination_name.as_str(), summary.counts().to_string()))
        });
        for check in &checks {
            let (title, status, conclusion) = phase_status(check.phase, check.status);
            let phase = check.phase.name();
            let destination = check.destination;
            let name = if repository.name() == project.project {
                format!("Forest / {destination} {phase}")
            } else {
                format!("Forest / {} / {destination} {phase}", project.project)
            };
            let external_id = format!(
                "forest/release-check/v2/{}/{}/{destination}/{phase}/{}",
                repository.repository_id(),
                project.project,
                sha.as_str()
            );
            let summary = match (check.status, check.superseded_by, &planned) {
                (StageStatus::Superseded, Some(reason), _) => reason,
                (_, _, Some((planned, line))) if *planned == destination => line.as_str(),
                _ => title,
            };
            self.github
                .upsert_commit_check(
                    &repository,
                    sha,
                    &CommitCheck {
                        name: &name,
                        external_id: &external_id,
                        status,
                        conclusion,
                        title,
                        summary,
                        details_url: &details_url,
                    },
                )
                .await?;
        }
        for environment in environments {
            let group: Vec<ReleaseStage<'_>> = stages
                .iter()
                .filter(|(env, _)| *env == environment)
                .map(|(_, stage)| *stage)
                .collect();
            let statuses: Vec<StageStatus> = group.iter().map(|s| s.status).collect();
            let check = render_release_check(
                &self.origin,
                forest_project,
                release,
                release_state(&statuses),
                &group,
            )?;
            let (_, _, deployment) = commit_status(&check, &statuses);
            let task = format!("deploy:{}", project.project);
            self.publish_deployment(
                &repository,
                sha,
                &CommitDeployment {
                    environment,
                    task: &task,
                    state: deployment,
                    description: check.title,
                    url: &check.details_url,
                },
            )
            .await?;
        }
        Ok(())
    }

    /// An installation without the Deployments permission keeps its checks;
    /// ask it again after an hour, in case its owner has accepted since.
    async fn publish_deployment(
        &self,
        repository: &RepositoryTarget,
        sha: CommitSha,
        deployment: &CommitDeployment<'_>,
    ) -> anyhow::Result<()> {
        let installation = repository.installation_id();
        let refused = self
            .deployments_refused
            .lock()
            .expect("deployments lock")
            .get(&installation)
            .is_some_and(|at| at.elapsed() < DEPLOYMENTS_RETRY);
        if refused {
            return Ok(());
        }
        let result = self
            .github
            .upsert_deployment(repository, sha, deployment)
            .await;
        let denied = match &result {
            Err(GitHubAnnotationError::PermissionDenied) => true,
            Err(GitHubAnnotationError::Rejected(status)) => {
                *status == reqwest::StatusCode::FORBIDDEN
                    || *status == reqwest::StatusCode::UNPROCESSABLE_ENTITY
            }
            _ => false,
        };
        if denied {
            self.deployments_refused
                .lock()
                .expect("deployments lock")
                .insert(installation, Instant::now());
            tracing::warn!(
                installation,
                "GitHub refused a deployment; publishing checks only for this installation"
            );
            return Ok(());
        }
        Ok(result?)
    }

    async fn publish_on_pull(
        &self,
        organisation: &str,
        intents: &[ReleaseIntentState],
        released: &Artifact,
    ) -> anyhow::Result<()> {
        let Some(reference) = &released.r#ref else {
            return Ok(());
        };
        let Ok(merge) = CommitSha::parse(&reference.commit_sha) else {
            return Ok(());
        };
        let Some(url) = reference.repo_url.as_deref() else {
            return Ok(());
        };
        let Some(repository) = self.named_repository(organisation, url).await? else {
            return Ok(());
        };
        if !self.binding_is_live(organisation, &repository).await? {
            return Ok(());
        }
        let branch = reference.branch.as_deref();
        let Some((number, head)) = self.merged_pull(&repository, merge, branch).await? else {
            return Ok(());
        };
        let Some(project) = &released.project else {
            return Ok(());
        };
        let target = PrTarget::new(repository, number, head.as_str().into(), GENERATION)?
            .for_project(&project.project)?;
        let current = || std::future::ready(Ok(true));
        let Some(rendered) = render_released(
            &self.origin,
            organisation,
            &target,
            merge,
            released,
            intents,
        )?
        else {
            return Ok(());
        };
        let _writer = self.lock_pull(&target).await?;
        self.publish(organisation, &target, &rendered, current)
            .await
    }

    async fn publish<F: Future<Output = Result<bool, GitHubAnnotationError>> + Send>(
        &self,
        organisation: &str,
        target: &PrTarget,
        rendered: &RenderedAnnotation<'_>,
        still_current: impl Fn() -> F,
    ) -> anyhow::Result<()> {
        let guard = || -> BoxFuture<'_, Result<bool, GitHubAnnotationError>> {
            let current = still_current();
            Box::pin(async move {
                Ok(current.await?
                    && self
                        .binding_is_live(organisation, target.repository())
                        .await
                        .map_err(|_| GitHubAnnotationError::Transport)?)
            })
        };
        match self
            .github
            .publish_rollout(target, rendered, None, guard)
            .await
        {
            Ok(()) | Err(GitHubAnnotationError::StalePublication) => Ok(()),
            Err(error) => Err(error.into()),
        }
    }

    async fn lock(
        &self,
        key: String,
    ) -> anyhow::Result<sqlx::pool::PoolConnection<sqlx::Postgres>> {
        let mut writer = self.db.acquire().await?;
        writer.close_on_drop();
        sqlx::query("SELECT pg_advisory_lock(hashtextextended($1, 0))")
            .bind(key)
            .execute(&mut *writer)
            .await?;
        Ok(writer)
    }

    async fn lock_pull(
        &self,
        target: &PrTarget,
    ) -> anyhow::Result<sqlx::pool::PoolConnection<sqlx::Postgres>> {
        self.lock(format!(
            "forage/github-pr-rollout/{}/{}/{}",
            target.repository().installation_id(),
            target.repository().repository_id(),
            target.number()
        ))
        .await
    }
}

fn keep_publish_error(error: &mut Option<anyhow::Error>, next: anyhow::Error) {
    if error.as_ref().is_none_or(permanent)
        || matches!(
            next.downcast_ref(),
            Some(GitHubAnnotationError::RateLimited(_))
        )
    {
        *error = Some(next);
    }
}

fn permanent(error: &anyhow::Error) -> bool {
    use GitHubAnnotationError::*;
    if error.downcast_ref::<RenderError>().is_some() {
        return true;
    }
    match error.downcast_ref::<GitHubAnnotationError>() {
        Some(
            InvalidAppId | InvalidApiBase | RenderTargetMismatch | PermissionDenied
            | InvalidResponse | ReconciliationLimit | CompletedCheck,
        ) => true,
        Some(Rejected(status)) => status.is_client_error(),
        _ => false,
    }
}

fn github_organisations(
    integrations: impl IntoIterator<Item = forage_core::integrations::Integration>,
) -> std::collections::HashSet<String> {
    integrations
        .into_iter()
        .filter(|i| {
            i.enabled
                && matches!(
                    i.config,
                    IntegrationConfig::GitHub {
                        suspended: false,
                        ..
                    }
                )
        })
        .map(|i| i.organisation)
        .collect()
}

pub(crate) struct RolloutWorker(pub Arc<Publisher>);

impl Component for RolloutWorker {
    fn info(&self) -> ComponentInfo {
        "forage/github-pr-rollout".into()
    }

    async fn run(&self, cancel: CancellationToken) -> Result<(), MadError> {
        let mut running: HashMap<String, JoinHandle<()>> = HashMap::new();
        let mut tick = tokio::time::interval(ORGANISATIONS_INTERVAL);
        loop {
            tokio::select! {
                _ = cancel.cancelled() => break,
                _ = tick.tick() => {}
            }
            let wanted = match self
                .0
                .integrations
                .list_integrations_of_type(IntegrationType::GitHub)
                .await
            {
                Ok(integrations) => github_organisations(integrations),
                Err(error) => {
                    tracing::warn!(%error, "listing GitHub integrations for rollout publication failed");
                    continue;
                }
            };
            running.retain(|org, handle| {
                let keep = wanted.contains(org) && !handle.is_finished();
                if !keep {
                    handle.abort();
                }
                keep
            });
            for org in wanted {
                if running.contains_key(&org) {
                    continue;
                }
                let Ok(token) = self.0.token().map(str::to_owned) else {
                    continue;
                };
                let worker = OrganisationRollouts {
                    publisher: self.0.clone(),
                    token,
                    organisation: org.clone(),
                };
                let cancel = cancel.child_token();
                running.insert(org, tokio::spawn(async move { worker.run(cancel).await }));
            }
        }
        for (_, handle) in running {
            handle.abort();
        }
        Ok(())
    }
}

struct OrganisationRollouts {
    publisher: Arc<Publisher>,
    token: String,
    organisation: String,
}

impl OrganisationRollouts {
    async fn run(&self, cancel: CancellationToken) {
        run_reconnecting(&self.organisation, SUBSCRIPTION.name, cancel, || {
            SUBSCRIPTION.consume(
                &self.publisher.forest,
                &self.token,
                &self.organisation,
                |event| async move { self.publisher.deliver(&self.organisation, &event).await },
            )
        })
        .await
    }
}
