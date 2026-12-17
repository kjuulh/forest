#[cfg(test)]
mod tests;

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use forage_core::integrations::github_pr::{
    AnnotationView, CheckConclusion, CheckState, CommitSha, ForestId, ForestOrigin, Label,
    MergeState, PlanView, PrTarget, PreviewPlan, ProjectRef, ReleaseCheck, ReleaseStage,
    RenderError, RenderedAnnotation, RepositoryTarget, Rollout, Scope, StageStatus, release_link,
    render, render_release_check,
};
use forage_core::integrations::{IntegrationConfig, IntegrationStore, IntegrationType};
use forage_core::platform::ReleaseIntentState;
use forage_grpc::{Artifact, OrgEvent};
use forest_plan_summary::{preview::PreviewDiff, read_opaque_worker_summary};
use futures_util::future::BoxFuture;
use notmad::{Component, ComponentInfo, MadError};
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;

use super::release::{MARKER_KEY, PLAN_DIFF_KEY, PLAN_SUMMARY_KEY, plan_outcome, saved_step};
use super::route::{PREVIEW, Route};
use super::wire::{annotation_pr_number, matching_ref};
use crate::durable_subscription::{DurableSubscription, run_reconnecting};
use crate::forest_client::GrpcForestClient;
use crate::providers::GitHubApp;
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

#[derive(Debug, PartialEq, Eq)]
enum Wake<'a> {
    Intent(&'a str),
    Preview {
        number: u64,
        environment: &'a str,
        destination: &'a str,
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
            environment: event.metadata.get("environment")?,
            destination: event.metadata.get("destination")?,
        }),
        _ => None,
    }
}

struct Proposal<'a> {
    annotation: &'a Artifact,
    number: u64,
    candidate: CommitSha,
}

fn proposal<'a>(route: &Route<'_>, annotation: &'a Artifact) -> Option<Proposal<'a>> {
    if annotation.metadata.get(MARKER_KEY).map(String::as_str) != Some("proposed")
        || source_type(annotation) != Some(PREVIEW)
    {
        return None;
    }
    let reference = matching_ref(route, annotation)?;
    Some(Proposal {
        annotation,
        number: annotation_pr_number(annotation)?,
        candidate: CommitSha::parse(&reference.commit_sha).ok()?,
    })
}

fn source_type(annotation: &Artifact) -> Option<&str> {
    annotation.source.as_ref()?.source_type.as_deref()
}

fn newest_proposal<'a>(
    route: &Route<'_>,
    annotations: &'a [Artifact],
    number: u64,
) -> Option<Proposal<'a>> {
    annotations
        .iter()
        .filter_map(|a| proposal(route, a))
        .find(|p| p.number == number)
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
    (!owner.is_empty() && !name.is_empty() && !name.contains('/')).then_some((owner, name))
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
        reason
            .as_deref()
            .filter(|r| r.starts_with("superseded"))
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

fn render_proposal<'t>(
    origin: &ForestOrigin,
    route: &Route<'_>,
    target: &'t PrTarget,
    annotation: &Artifact,
) -> anyhow::Result<RenderedAnnotation<'t>> {
    let metadata = &annotation.metadata;
    let summary = metadata
        .get(PLAN_SUMMARY_KEY)
        .and_then(|value| read_opaque_worker_summary(value.as_bytes()).ok());
    let (state, plan) = plan_outcome(metadata, summary.as_ref());
    let project = ProjectRef {
        organisation: ForestId::new(route.organisation)?,
        project: ForestId::new(route.project_name())?,
    };
    let scope = Scope {
        project,
        environment: Label::new(route.environment)?,
        destination: Label::new(route.destination)?,
        root: Some(Label::new(".")?),
    };
    let diff = metadata
        .get(PLAN_DIFF_KEY)
        .and_then(|json| PreviewDiff::read(json));
    let plans = [PreviewPlan {
        scope,
        release: ForestId::new(&annotation.slug)?,
        plan,
        diff: diff.as_ref(),
    }];
    Ok(render(
        target,
        &AnnotationView::Trusted {
            origin,
            project,
            route: None,
            rollout: Rollout::Open {
                state,
                plans: &plans,
            },
        },
    )?)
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
        let key = format!("{organisation}/{owner}/{name}").to_ascii_lowercase();
        if let Some(known) = self
            .repositories
            .lock()
            .expect("repositories lock")
            .get(&key)
        {
            return Ok(Some(known.clone()));
        }
        let installation = self
            .integrations
            .list_integrations(organisation)
            .await?
            .into_iter()
            .filter(|i| i.enabled)
            .find_map(|i| match i.config {
                IntegrationConfig::GitHub {
                    installation_id,
                    suspended: false,
                    account_login,
                    ..
                } if account_login.eq_ignore_ascii_case(owner) => {
                    u64::try_from(installation_id).ok()
                }
                _ => None,
            });
        let Some(installation) = installation else {
            return Ok(None);
        };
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
        let destinations = self.forest.github_source_destinations(organisation).await?;
        let installations = self.integrations.list_integrations(organisation).await?;
        let routes: Vec<Route<'_>> = destinations
            .iter()
            .filter_map(|d| {
                Route::configured(d, organisation, |owner, configured| {
                    let mut matching = installations.iter().filter(|i| i.enabled).filter_map(|i| {
                        match &i.config {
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
                        }
                    });
                    let installation = matching.next()?;
                    matching
                        .all(|id| id == installation)
                        .then_some(installation)
                })
            })
            .filter(|route| route.project_name() == project)
            .collect();
        let annotations = self
            .forest
            .project_annotations(organisation, project)
            .await
            .map_err(anyhow::Error::msg)?;
        let id = match wake {
            Wake::Preview {
                number,
                environment,
                destination,
            } => {
                for route in routes
                    .iter()
                    .filter(|r| r.destination == destination && r.environment == environment)
                {
                    self.publish_proposal(route, &annotations, number).await?;
                }
                return Ok(());
            }
            Wake::Intent(id) => id,
        };
        let intents = self
            .forest
            .get_release_intent_states_for_notifications(self.token()?, organisation, project)
            .await
            .map_err(anyhow::Error::msg)?;
        let Some(intent) = intents
            .iter()
            .find(|i| i.release_intent_id == id && i.project == project)
        else {
            return Ok(());
        };
        for annotation in annotations
            .iter()
            .filter(|a| a.artifact_id == intent.artifact_id)
        {
            if source_type(annotation) == Some(PREVIEW) {
                let proposed = routes
                    .iter()
                    .filter(|route| {
                        intent.steps.iter().any(|step| {
                            step.destination_name == route.destination
                                && step.environment == route.environment
                        })
                    })
                    .find_map(|route| Some((route, proposal(route, annotation)?.number)));
                if let Some((route, number)) = proposed {
                    self.publish_proposal(route, &annotations, number).await?;
                }
            } else if !annotation.metadata.contains_key(MARKER_KEY) {
                self.publish_release(organisation, &intents, annotation)
                    .await?;
            }
        }
        Ok(())
    }

    async fn publish_proposal(
        &self,
        route: &Route<'_>,
        annotations: &[Artifact],
        number: u64,
    ) -> anyhow::Result<()> {
        let Some(proposed) = newest_proposal(route, annotations, number) else {
            return Ok(());
        };
        if !self
            .binding_is_live(route.organisation, &route.repository)
            .await?
        {
            return Ok(());
        }
        let candidate = proposed.candidate;
        let live_head = || {
            self.github
                .native_preview_head(&route.repository, number, route.branch(), candidate)
        };
        let Some(current_head) = live_head().await? else {
            return Ok(());
        };
        if !self
            .github
            .native_preview_has_head(&route.repository, candidate, current_head)
            .await?
        {
            return Ok(());
        }
        let target = PrTarget::new(
            route.repository.clone(),
            number,
            current_head.as_str().into(),
            GENERATION,
        )?
        .for_project(route.project_name())?;
        let open = || async { Ok(live_head().await? == Some(current_head)) };
        let rendered = render_proposal(&self.origin, route, &target, proposed.annotation)?;
        let _writer = self.lock_pull(&target).await?;
        if !open().await?
            || !self
                .binding_is_live(route.organisation, &route.repository)
                .await?
        {
            return Ok(());
        }
        let Some(details_url) = rendered.details_url() else {
            return Ok(());
        };
        let (status, conclusion) = preview_gate_status(rendered.check_state());
        // GitHub rulesets expect an App check on the PR head. We plan the
        // verified test merge, and strict branch rules keep that head current.
        let gate = self
            .github
            .upsert_commit_check(
                &route.repository,
                current_head,
                &CommitCheck {
                    name: &format!("Forest preview / {} ({})", route.destination, route.branch()),
                    external_id: &format!(
                        "forest/preview/{}/{}/{}/{}",
                        route.organisation,
                        route.destination,
                        route.branch(),
                        number
                    ),
                    status,
                    conclusion,
                    title: rendered.check_title(),
                    summary: rendered.check_summary(),
                    details_url,
                },
            )
            .await;
        // These use different GitHub permissions. A failed comment must not
        // suppress the required check, and a failed check must not hide the plan.
        let rollout = self.publish(route.organisation, &target, &rendered, open).await;
        gate?;
        rollout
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
