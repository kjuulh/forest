#[cfg(test)]
mod tests;

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use forage_core::integrations::github_pr::{
    AnnotationView, ApprovalPolicy, CommitSha, ForestId, ForestOrigin, Label, MergeState, PrTarget,
    PreviewPlan, ProjectRef, Provenance, ReleaseStage, RenderError, RenderedAnnotation,
    RepositoryTarget, ResolvedRoute, Rollout, RouteComparison, RouteDisposition, RouteSnapshot,
    RouteStage, Scope, StageGate, StageStatus, render,
};
use forage_core::integrations::{IntegrationConfig, IntegrationStore, IntegrationType};
use forage_core::platform::ReleaseIntentState;
use forage_grpc::{Artifact, OrgEvent};
use forest_plan_summary::{preview::PreviewDiff, read_opaque_worker_summary};
use futures_util::future::BoxFuture;
use notmad::{Component, ComponentInfo, MadError};
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;

use super::route::{DESTINATION, PREVIEW, PUSH, Route};
use crate::durable_subscription::{DurableSubscription, run_reconnecting};
use crate::forest_client::GrpcForestClient;
use crate::github_pr_preview::merged::{
    Lane, merge_annotation, release_status, render_merge, sealed_view,
};
use crate::github_pr_preview::{
    BASE_KEY, HEAD_KEY, INSTALLATION_KEY, MARKER_KEY, NUMBER_KEY, PLAN_DIFF_KEY, PLAN_STATE_KEY,
    PLAN_SUMMARY_KEY, REPOSITORY_KEY, TARGET_BRANCH_KEY, plan_outcome,
};
use crate::providers::GitHubApp;
use crate::providers::github_annotations::GitHubAnnotationError;
use crate::providers::github_annotations::pr_inputs::native::PullState;

const SUBSCRIPTION: DurableSubscription = DurableSubscription {
    name: "forage-github-pr-rollout-v1",
    resource_types: &["approval", "github_pr_observation", "pipeline", "release"],
    from_latest: true,
};
const GENERATION: u64 = 1;
const ORGANISATIONS_INTERVAL: Duration = Duration::from_secs(60);
const MAX_ATTEMPTS: u32 = 8;
const MERGED_CACHE: usize = 512;

pub(crate) struct Publisher {
    origin: ForestOrigin,
    github: Arc<GitHubApp>,
    integrations: Arc<dyn IntegrationStore>,
    forest: Arc<GrpcForestClient>,
    db: sqlx::PgPool,
    merged: Mutex<HashMap<(u64, String), (u64, CommitSha)>>,
    repositories: Mutex<HashMap<String, RepositoryTarget>>,
    pilot_repository: Option<u64>,
    provider_not_before: Mutex<Option<Instant>>,
    failing: Mutex<HashMap<String, (i64, u32)>>,
}

#[derive(Debug, PartialEq, Eq)]
enum Wake<'a> {
    Intent(&'a str),
    Preview {
        number: u64,
        head: &'a str,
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
            head: event.metadata.get("head_sha")?,
            destination: event.metadata.get("destination")?,
        }),
        _ => None,
    }
}

struct Proposal<'a> {
    annotation: &'a Artifact,
    number: u64,
    head: &'a str,
}

fn proposal<'a>(route: &Route<'_>, annotation: &'a Artifact) -> Option<Proposal<'a>> {
    let metadata = &annotation.metadata;
    let text = |key: &str| metadata.get(key).map(String::as_str);
    let number = |key: &str| text(key).and_then(|v| v.parse::<u64>().ok());
    (text(MARKER_KEY) == Some("native")
        && source_type(annotation) == Some(PREVIEW)
        && text(DESTINATION) == Some(route.destination)
        && text(TARGET_BRANCH_KEY) == Some(route.branch())
        && number(INSTALLATION_KEY) == Some(route.repository.installation_id())
        && number(REPOSITORY_KEY) == Some(route.repository.repository_id()))
    .then(|| {
        Some(Proposal {
            annotation,
            number: number(NUMBER_KEY).filter(|n| *n != 0)?,
            head: text(HEAD_KEY)?,
        })
    })
    .flatten()
}

fn source_type(annotation: &Artifact) -> Option<&str> {
    annotation.source.as_ref()?.source_type.as_deref()
}

fn is_push(route: &Route<'_>, annotation: &Artifact) -> bool {
    let metadata = &annotation.metadata;
    source_type(annotation) == Some(PUSH)
        && !metadata.contains_key(MARKER_KEY)
        && metadata.get(DESTINATION).map(String::as_str) == Some(route.destination)
        && metadata
            .get("forest_native_repository_id")
            .and_then(|id| id.parse::<u64>().ok())
            == Some(route.repository.repository_id())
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

/// Final only once nothing is running or waiting: a check completes once,
/// so one failed stage must not seal it while another is still moving.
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
    for intent in intents
        .iter()
        .filter(|i| i.project == project && i.artifact_id == released.artifact_id)
    {
        let id = Label::new(&intent.release_intent_id)?;
        for stage in &intent.stages {
            stages.push(ReleaseStage {
                name: Label::new(&stage.stage_id)?,
                environment: stage.environment.as_deref().map(Label::new).transpose()?,
                status: stage_status(&stage.status, stage.approval_status.as_deref()),
                intent: id,
            });
        }
        if intent.stages.is_empty() {
            for step in &intent.steps {
                stages.push(ReleaseStage {
                    name: Label::new(&step.destination_name)?,
                    environment: Some(Label::new(&step.environment)?),
                    status: stage_status(&step.status, None),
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
    Ok(Some(render(
        target,
        &AnnotationView::Trusted {
            origin,
            project,
            route: None,
            rollout: Rollout::Released {
                merge_sha: merge,
                state: release_state(&statuses),
                project,
                release: ForestId::new(&released.slug)?,
                stages: &stages,
            },
        },
    )?))
}

struct Names {
    plan_stage: String,
    deploy_stage: String,
}

impl Names {
    fn new(route: &Route<'_>) -> Self {
        Self {
            plan_stage: format!("plan-{}", route.destination),
            deploy_stage: format!("deploy-{}", route.destination),
        }
    }

    fn lane<'a>(&'a self, route: &'a Route<'_>) -> Lane<'a> {
        Lane {
            project: route.project_name(),
            environment: route.environment,
            destination: route.destination,
            branch: route.branch(),
            plan_stage: &self.plan_stage,
            deploy_stage: &self.deploy_stage,
        }
    }
}

fn render_proposal<'t>(
    origin: &ForestOrigin,
    route: &Route<'_>,
    target: &'t PrTarget,
    annotation: &Artifact,
) -> anyhow::Result<RenderedAnnotation<'t>> {
    let metadata = &annotation.metadata;
    let names = Names::new(route);
    let base_sha = CommitSha::parse(
        metadata
            .get(BASE_KEY)
            .ok_or(RenderError::InvalidCommitSha)?,
    )?;
    let resolved_at = chrono::DateTime::parse_from_rfc3339(&annotation.created_at)
        .map_err(|_| RenderError::InvalidLabel)?
        .with_timezone(&chrono::Utc);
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
    let plan_stage = Label::new(&names.plan_stage)?;
    let after_plan = [plan_stage];
    let approval = [StageGate::Approval(ApprovalPolicy::Human)];
    let stages = [
        RouteStage {
            name: plan_stage,
            depends_on: &[],
            gates: &approval,
        },
        RouteStage {
            name: Label::new(&names.deploy_stage)?,
            depends_on: &after_plan,
            gates: &[],
        },
    ];
    let routes = [ResolvedRoute {
        trigger: Label::new(PUSH)?,
        provenance: Provenance::Project,
        pipeline: Some(Label::new(route.destination)?),
        disposition: RouteDisposition::Enabled(scope),
        stages: &stages,
    }];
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
            route: Some(RouteComparison {
                target_branch: Label::new(route.branch())?,
                base_sha,
                resolved_at,
                before: RouteSnapshot::Resolved(&routes),
                candidate: RouteSnapshot::Resolved(&routes),
                registered: None,
            }),
            rollout: Rollout::Open {
                state,
                plans: &plans,
            },
        },
    )?)
}

impl Publisher {
    pub(crate) fn new(
        origin: ForestOrigin,
        github: Arc<GitHubApp>,
        integrations: Arc<dyn IntegrationStore>,
        forest: Arc<GrpcForestClient>,
        db: sqlx::PgPool,
        pilot_repository: Option<u64>,
    ) -> Self {
        Self {
            origin: origin.with_configured_pipeline_images(github.webhook_secret.as_bytes()),
            github,
            integrations,
            forest,
            db,
            merged: Mutex::default(),
            repositories: Mutex::default(),
            pilot_repository,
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
        let routes: Vec<Route<'_>> = destinations
            .iter()
            .filter_map(|d| Route::configured(d, organisation))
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
                head,
                destination,
            } => {
                for route in routes.iter().filter(|r| r.destination == destination) {
                    self.publish_proposal(route, &annotations, number, Some(head))
                        .await?;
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
        let Some(artifact) = intents
            .iter()
            .find(|i| i.release_intent_id == id && i.project == project)
            .map(|i| i.artifact_id.as_str())
        else {
            return Ok(());
        };
        let released: Vec<&Artifact> = annotations
            .iter()
            .filter(|a| a.artifact_id == artifact)
            .collect();
        for annotation in released {
            let proposed = routes
                .iter()
                .find_map(|route| Some((route, proposal(route, annotation)?.number)));
            if let Some((route, number)) = proposed {
                self.publish_proposal(route, &annotations, number, None)
                    .await?;
            } else if !annotation.metadata.contains_key(MARKER_KEY) {
                let route = routes.iter().find(|route| is_push(route, annotation));
                self.publish_release(organisation, route, &annotations, &intents, annotation)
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
        head: Option<&str>,
    ) -> anyhow::Result<()> {
        let Some(proposed) = newest_proposal(route, annotations, number) else {
            return Ok(());
        };
        if head.is_some_and(|head| head != proposed.head)
            || self.pilot_repository == Some(route.repository.repository_id())
            || !self
                .binding_is_live(route.organisation, &route.repository)
                .await?
        {
            return Ok(());
        }
        let target = PrTarget::new(
            route.repository.clone(),
            number,
            proposed.head.into(),
            GENERATION,
        )?
        .for_project(route.project_name())?;
        let head = CommitSha::parse(target.head_sha())?;
        let open = || -> BoxFuture<'_, Result<bool, GitHubAnnotationError>> {
            Box::pin(async move {
                Ok(self
                    .github
                    .native_pull_state(&route.repository, number, route.branch())
                    .await?
                    == PullState::Open { head })
            })
        };
        if !open().await? {
            return Ok(());
        }
        let rendered = render_proposal(&self.origin, route, &target, proposed.annotation)?;
        let _writer = self.lock(&target).await?;
        self.publish(route.organisation, &target, &rendered, open)
            .await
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
        route: Option<&Route<'_>>,
        annotations: &[Artifact],
        intents: &[ReleaseIntentState],
        released: &Artifact,
    ) -> anyhow::Result<()> {
        let Some(reference) = &released.r#ref else {
            return Ok(());
        };
        let Ok(merge) = CommitSha::parse(&reference.commit_sha) else {
            return Ok(());
        };
        let repository = match (route, reference.repo_url.as_deref()) {
            (Some(route), _) => Some(route.repository.clone()),
            (None, Some(url)) => self.named_repository(organisation, url).await?,
            (None, None) => None,
        };
        let Some(repository) = repository else {
            return Ok(());
        };
        if self.pilot_repository == Some(repository.repository_id())
            || !self.binding_is_live(organisation, &repository).await?
        {
            return Ok(());
        }
        let branch = route.map(Route::branch).or(reference.branch.as_deref());
        let Some((number, head)) = self.merged_pull(&repository, merge, branch).await? else {
            return Ok(());
        };
        let Some(project) = released.project.as_ref() else {
            return Ok(());
        };
        let target = PrTarget::new(repository.clone(), number, head.as_str().into(), GENERATION)?
            .for_project(&project.project)?;
        let current = || std::future::ready(Ok(true));
        let Some(route) = route else {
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
            let _writer = self.lock(&target).await?;
            return self
                .publish(organisation, &target, &rendered, current)
                .await;
        };
        let preview = annotations
            .iter()
            .filter_map(|a| proposal(route, a))
            .filter(|p| p.number == number && p.head == head.as_str())
            .map(|p| p.annotation)
            .find(|a| a.metadata.get(PLAN_STATE_KEY).is_some_and(|s| s == "ready"));
        let names = Names::new(route);
        let lane = names.lane(route);
        let release = merge_annotation(&lane, organisation, merge, annotations)
            .and_then(|a| release_status(&lane, a, intents));
        let rendered = render_merge(
            &lane,
            &target,
            &self.origin,
            organisation,
            merge,
            release.as_ref(),
            preview,
        )?;
        let _writer = self.lock(&target).await?;
        let result = self
            .publish(organisation, &target, &rendered, current)
            .await;
        if !result.as_ref().is_err_and(|e| {
            matches!(
                e.downcast_ref::<GitHubAnnotationError>(),
                Some(GitHubAnnotationError::CompletedCheck)
            )
        }) {
            return result;
        }
        if release.is_some() {
            return Ok(());
        }
        let Some(summary) = self.github.completed_rollout_summary(&target).await? else {
            return result;
        };
        if let Some(view) = sealed_view(
            &lane,
            &target,
            &self.origin,
            organisation,
            merge,
            annotations,
            intents,
            &summary,
            preview,
        )? {
            self.publish(organisation, &target, &view, current).await?;
        }
        Ok(())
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
        target: &PrTarget,
    ) -> anyhow::Result<sqlx::pool::PoolConnection<sqlx::Postgres>> {
        let mut writer = self.db.acquire().await?;
        writer.close_on_drop();
        sqlx::query("SELECT pg_advisory_lock(hashtextextended($1, 0))")
            .bind(format!(
                "forage/github-pr-rollout/{}/{}/{}",
                target.repository().installation_id(),
                target.repository().repository_id(),
                target.number()
            ))
            .execute(&mut *writer)
            .await?;
        Ok(writer)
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
