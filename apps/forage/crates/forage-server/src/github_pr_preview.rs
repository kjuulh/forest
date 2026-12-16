//! The enrolled PR follows its preview, then its merged release. Events
//! invalidate reads; GitHub owns the revision and Forest the release status.

pub(crate) mod merged;

use std::collections::HashMap;
use std::num::NonZeroU64;
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicBool, Ordering},
};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use forage_core::integrations::github_pr::observation::{Hint, decode_verified};
use forage_core::integrations::github_pr::{
    AnnotationView, CommitSha, FailureReason, ForestId, ForestOrigin, Label, PlanView, PrTarget,
    PreviewPlan, PreviewState, ProjectRef, Provenance, RepositoryTarget, ResolvedRoute, Rollout,
    RouteComparison, RouteDisposition, RouteSnapshot, RouteStage, Scope as RenderScope, render,
};
use forage_core::integrations::{IntegrationConfig, IntegrationStore};
use forage_grpc::record_github_pr_observation_request;
use forest_plan_summary::{preview::PreviewDiff, read_opaque_worker_summary};
use notmad::{Component, ComponentInfo, MadError};
use serde::Deserialize;
use tokio_util::sync::CancellationToken;

use crate::durable_subscription::{DurableSubscription, run_reconnecting};
use crate::forest_client::{GrpcForestClient, service_request};
use crate::providers::GitHubApp;
use crate::providers::github_annotations::GitHubAnnotationError;
use crate::providers::github_annotations::pr_inputs::hubspot_plan_source::{
    HubspotRevision, HubspotSourcePin,
};

const GITHUB_ACTIONS: NonZeroU64 = NonZeroU64::new(15368).unwrap();
/// The earlier validation-only check used generation 1 on the same head.
const PREVIEW_GENERATION: u64 = 2;
const SUBSCRIPTION: DurableSubscription = DurableSubscription {
    name: "forage-github-pr-preview-v1",
    resource_types: &["approval", "github_pr_observation", "pipeline", "release"],
    from_latest: false,
};
const PROJECT: &str = "infrastructure-hubspot";
const ENVIRONMENT: &str = "hubspot";
const DESTINATION: &str = "hubspot";
const PIPELINE: &str = "hubspot-preview";
const PLAN_STAGE: &str = "plan-hubspot";
const TARGET_BRANCH: &str = "main";
pub(crate) const MARKER_KEY: &str = "forest_pr_preview";
const MARKER_VALUE: &str = "hubspot";
pub(crate) const HEAD_KEY: &str = "forest_pr_head";
pub(crate) const BASE_KEY: &str = "forest_pr_base";
const CANDIDATE_KEY: &str = "forest_pr_candidate";
pub(crate) const INSTALLATION_KEY: &str = "forest_pr_installation_id";
pub(crate) const REPOSITORY_KEY: &str = "forest_pr_repository_id";
pub(crate) const NUMBER_KEY: &str = "forest_pr_number";
pub(crate) const TARGET_BRANCH_KEY: &str = "forest_pr_target_branch";
pub(crate) const PLAN_STATE_KEY: &str = "forest_pr_plan_state";
pub(crate) const PLAN_SUMMARY_KEY: &str = "forest_pr_plan_summary";
pub(crate) const PLAN_DIFF_KEY: &str = "forest_pr_plan_diff";
const PLAN_FAILURE_KEY: &str = "forest_pr_plan_failure";

#[derive(Clone)]
pub(crate) struct Scope {
    organisation: String,
    repository: RepositoryTarget,
    pull_request: NonZeroU64,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ScopeConfig {
    organisation: String,
    installation_id: NonZeroU64,
    repository_id: NonZeroU64,
    owner: String,
    repository: String,
    pull_request: NonZeroU64,
}

pub(crate) fn parse_scope(value: &str) -> Result<Scope, String> {
    let input: ScopeConfig = serde_json::from_str(value)
        .map_err(|_| "expected an organisation, installation_id, repository_id, owner, repository and pull_request JSON object".to_owned())?;
    if !(1..=100).contains(&input.organisation.len())
        || !input
            .organisation
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'_' | b'-'))
        || i64::try_from(input.installation_id.get()).is_err()
        || i64::try_from(input.repository_id.get()).is_err()
        || i64::try_from(input.pull_request.get()).is_err()
    {
        return Err("invalid organisation or GitHub identity".into());
    }
    let repository = RepositoryTarget::new(
        input.installation_id.get(),
        input.repository_id.get(),
        input.owner,
        input.repository,
    )
    .map_err(|error| error.to_string())?;
    Ok(Scope {
        organisation: input.organisation,
        repository,
        pull_request: input.pull_request,
    })
}

impl Scope {
    pub(crate) fn repository_id(&self) -> u64 {
        self.repository.repository_id()
    }

    fn wants_event(&self, event: &forage_grpc::OrgEvent) -> bool {
        event.organisation == self.organisation
            && event.resource_type == "github_pr_observation"
            && event
                .metadata
                .get("installation_id")
                .and_then(|id| id.parse().ok())
                == Some(self.repository.installation_id())
            && event
                .metadata
                .get("repository_id")
                .and_then(|id| id.parse().ok())
                == Some(self.repository.repository_id())
            && match event.action.as_str() {
                "pull_request" | "preview_plan_updated" => {
                    event.resource_id.parse::<NonZeroU64>().ok() == Some(self.pull_request)
                }
                "branch_moved" | "validation_finished" | "check_rerequested" => true,
                _ => false,
            }
    }
}

pub(crate) struct Bot {
    scope: Scope,
    origin: ForestOrigin,
    github: Arc<GitHubApp>,
    integrations: Arc<dyn IntegrationStore>,
    forest: Arc<GrpcForestClient>,
    db: sqlx::PgPool,
    app_id: NonZeroU64,
    provider_not_before: Mutex<Option<Instant>>,
}

impl Bot {
    pub(crate) fn new(
        scope: Scope,
        origin: ForestOrigin,
        github: Arc<GitHubApp>,
        integrations: Arc<dyn IntegrationStore>,
        forest: Arc<GrpcForestClient>,
        db: sqlx::PgPool,
    ) -> anyhow::Result<Self> {
        anyhow::ensure!(
            forest.service_account_key().is_some(),
            "FORAGE_GITHUB_PR_PREVIEW requires FOREST_SERVICE_ACCOUNT_API_KEY"
        );
        let app_id = github.annotation_app_id()?;
        anyhow::ensure!(
            !github.webhook_secret.is_empty(),
            "FORAGE_GITHUB_PR_PREVIEW requires GITHUB_APP_WEBHOOK_SECRET"
        );
        Ok(Self {
            scope,
            origin: origin.with_pipeline_images(github.webhook_secret.as_bytes(), DESTINATION),
            github,
            integrations,
            forest,
            db,
            app_id,
            provider_not_before: Mutex::new(None),
        })
    }

    pub(crate) fn pipeline_svg(&self, image: &str) -> Option<String> {
        self.origin.pipeline_svg(image)
    }

    pub(crate) async fn ingest(
        &self,
        event: &str,
        delivery_id: &str,
        body: &[u8],
    ) -> Result<(), IngestError> {
        let Some(observation) =
            decode_verified(event, delivery_id, body, self.app_id, GITHUB_ACTIONS)
                .map_err(|_| IngestError::Invalid)?
        else {
            return Ok(());
        };
        if observation.installation_id.get() != self.scope.repository.installation_id()
            || observation.repository_id.get() != self.scope.repository.repository_id()
        {
            return Ok(());
        }
        use record_github_pr_observation_request::Hint as Wire;
        let hint = match observation.hint {
            Hint::PullRequest { number } if number == self.scope.pull_request => {
                Wire::PrNumber(number.get())
            }
            Hint::PullRequest { .. } => return Ok(()),
            Hint::BranchMoved => Wire::BranchMoved(true),
            Hint::ValidationFinished { check_run_id } => {
                Wire::ValidationCheckRunId(check_run_id.get())
            }
            Hint::CheckRerequested { check_run_id } => {
                Wire::RerequestedCheckRunId(check_run_id.get())
            }
        };
        if !self
            .binding_is_live()
            .await
            .map_err(|_| IngestError::Unavailable)?
        {
            return Ok(());
        }
        let request = service_request(
            self.token(),
            forage_grpc::RecordGithubPrObservationRequest {
                delivery_id: observation.delivery_id.to_string(),
                installation_id: observation.installation_id.get(),
                repository_id: observation.repository_id.get(),
                hint: Some(hint),
            },
        )
        .map_err(|_| IngestError::Unavailable)?;
        let receipt = self
            .forest
            .github_pr_observation_client()
            .record_github_pr_observation(request)
            .await
            .map_err(|_| IngestError::Unavailable)?
            .into_inner();
        if receipt.recorded {
            tracing::info!(
                pr = self.scope.pull_request.get(),
                "recorded GitHub preview wake in Forest"
            );
        }
        Ok(())
    }

    fn token(&self) -> &str {
        self.forest
            .service_account_key()
            .expect("validated preview service account")
    }

    async fn binding_is_live(&self) -> anyhow::Result<bool> {
        let installation_id = self.scope.repository.installation_id() as i64;
        let Some((organisation, integration_id)) = self
            .integrations
            .get_github_installation_binding(installation_id)
            .await?
        else {
            return Ok(false);
        };
        if organisation != self.scope.organisation {
            return Ok(false);
        }
        let integration = self
            .integrations
            .get_integration(&organisation, &integration_id)
            .await?;
        Ok(integration.enabled
            && matches!(integration.config,
                IntegrationConfig::GitHub { installation_id: known, suspended: false, account_login, .. }
                    if known == installation_id && account_login.eq_ignore_ascii_case(self.scope.repository.owner())
            ))
    }

    async fn current_target(
        &self,
    ) -> Result<Option<(PrTarget, HubspotRevision)>, GitHubAnnotationError> {
        let Some(revision) = self
            .github
            .current_hubspot_revision(&self.scope.repository, self.scope.pull_request.get())
            .await?
        else {
            return Ok(None);
        };
        let target = PrTarget::new(
            self.scope.repository.clone(),
            self.scope.pull_request.get(),
            revision.head().as_str().to_string(),
            PREVIEW_GENERATION,
        )
        .map_err(|_| GitHubAnnotationError::InvalidResponse)?;
        Ok(Some((target, revision)))
    }

    async fn current_matches(
        &self,
        target: &PrTarget,
        revision: &HubspotRevision,
    ) -> Result<bool, GitHubAnnotationError> {
        Ok(self
            .current_target()
            .await?
            .is_some_and(|(current, current_revision)| {
                current == *target && same_revision(&current_revision, revision)
            }))
    }

    async fn current_head_target(&self) -> Result<Option<PrTarget>, GitHubAnnotationError> {
        let Some(target) = self
            .github
            .current_validation_target(&self.scope.repository, self.scope.pull_request)
            .await?
        else {
            return Ok(None);
        };
        PrTarget::new(
            self.scope.repository.clone(),
            self.scope.pull_request.get(),
            target.head_sha().to_string(),
            PREVIEW_GENERATION,
        )
        .map(Some)
        .map_err(|_| GitHubAnnotationError::InvalidResponse)
    }

    async fn current_head_matches(&self, target: &PrTarget) -> Result<bool, GitHubAnnotationError> {
        Ok(self
            .current_head_target()
            .await?
            .is_some_and(|current| current == *target))
    }

    async fn publication_target_matches(
        &self,
        target: &PrTarget,
        revision: Option<&HubspotRevision>,
    ) -> Result<bool, GitHubAnnotationError> {
        match revision {
            Some(revision) => self.current_matches(target, revision).await,
            None => self.current_head_matches(target).await,
        }
    }

    async fn publish_stale_for_head(&self, target: &PrTarget) -> anyhow::Result<()> {
        if let Some(annotation) = self.current_head_annotation(target).await? {
            self.publish_annotation(target, &annotation, None, None)
                .await?;
        }
        Ok(())
    }

    async fn reconcile(&self, wake: Wake) -> anyhow::Result<()> {
        if self
            .provider_not_before
            .lock()
            .expect("preview rate-limit lock")
            .is_some_and(|at| Instant::now() < at)
        {
            anyhow::ensure!(
                !wake.must_deliver(),
                "defer GitHub event until provider budget resets"
            );
            return Ok(());
        }
        let outcome = self.reconcile_once(wake).await;
        if let Err(error) = &outcome
            && let Some(GitHubAnnotationError::RateLimited(limit)) = error.downcast_ref()
        {
            let unix_now = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap_or_default()
                .as_secs();
            let reset_delay = limit
                .reset_unix_seconds
                .map_or(0, |reset| reset.saturating_sub(unix_now));
            let delay = Duration::from_secs(
                reset_delay
                    .max(limit.retry_after_seconds.unwrap_or_default())
                    .max(60),
            );
            *self
                .provider_not_before
                .lock()
                .expect("preview rate-limit lock") = Some(
                Instant::now()
                    .checked_add(delay)
                    .unwrap_or_else(|| Instant::now() + Duration::from_secs(86400)),
            );
        }
        outcome
    }

    async fn reconcile_once(&self, wake: Wake) -> anyhow::Result<()> {
        // One session-level advisory lock per enrolled PR. No open SQL
        // transaction during GitHub I/O. A cancelled/dropped connection never
        // returns to the pool still holding the lock.
        let mut writer = if wake.must_deliver() {
            self.db.acquire().await?
        } else if let Some(writer) = self.db.try_acquire() {
            writer
        } else {
            return Ok(());
        };
        writer.close_on_drop();
        let lock_key = format!(
            "forage/github-pr-preview/{}/{}/{}/{}",
            self.scope.organisation,
            self.scope.repository.installation_id(),
            self.scope.repository.repository_id(),
            self.scope.pull_request
        );
        let owns: bool = sqlx::query_scalar("SELECT pg_try_advisory_lock(hashtextextended($1, 0))")
            .bind(lock_key)
            .fetch_one(&mut *writer)
            .await?;
        anyhow::ensure!(
            owns || !wake.must_deliver(),
            "defer GitHub event until lock available"
        );
        if !owns || !self.binding_is_live().await? {
            return Ok(());
        }
        if matches!(wake, Wake::Release) {
            return self.reconcile_merge().await;
        }
        self.reconcile_preview(wake).await
    }

    async fn reconcile_preview(&self, wake: Wake) -> anyhow::Result<()> {
        let rerun = wake.rerun();
        let Some(head_target) = self.current_head_target().await? else {
            return self.reconcile_merge().await;
        };
        let Some((target, revision)) = self.current_target().await? else {
            self.publish_stale_for_head(&head_target).await?;
            return Ok(());
        };
        if revision.target_branch() != TARGET_BRANCH {
            self.publish_stale_for_head(&head_target).await?;
            return Ok(());
        }
        if target != head_target {
            return Ok(());
        }
        let mut annotation = self.current_annotation(&target, &revision).await?;
        if annotation.is_none() {
            // Repair a finished preview after a restart without starting work
            // from a timer or check re-request alone.
            if !matches!(wake, Wake::Observe) {
                return Ok(());
            }
            let prepared = match self.ensure_annotation(&target, &revision).await {
                Ok(prepared) => prepared,
                Err(error) => {
                    self.publish_stale_for_head(&target).await?;
                    return Err(error);
                }
            };
            if !prepared {
                self.publish_stale_for_head(&target).await?;
                return Ok(());
            }
            let Some((current, current_revision)) = self.current_target().await? else {
                self.publish_stale_for_head(&target).await?;
                return Ok(());
            };
            if current != target || !same_revision(&current_revision, &revision) {
                self.publish_stale_for_head(&target).await?;
                return Ok(());
            }
            annotation = self.current_annotation(&current, &current_revision).await?;
            let Some(annotation) = annotation else {
                self.publish_stale_for_head(&target).await?;
                return Ok(());
            };
            self.publish_annotation(&current, &annotation, Some(&current_revision), rerun)
                .await?;
            return Ok(());
        }
        let Some(annotation) = annotation else {
            return Ok(());
        };
        self.publish_annotation(&target, &annotation, Some(&revision), rerun)
            .await?;
        Ok(())
    }

    async fn current_head_annotation(
        &self,
        target: &PrTarget,
    ) -> anyhow::Result<Option<forage_grpc::Artifact>> {
        let annotations = self
            .forest
            .project_annotations(&self.scope.organisation, PROJECT)
            .await
            .map_err(anyhow::Error::msg)?;
        Ok(annotations
            .into_iter()
            .find(|a| self.matches_preview(target, a)))
    }

    fn matches_preview(&self, target: &PrTarget, artifact: &forage_grpc::Artifact) -> bool {
        let metadata = &artifact.metadata;
        let number = |key| metadata.get(key).and_then(|v| v.parse::<u64>().ok());
        metadata.get(MARKER_KEY).map(String::as_str) == Some(MARKER_VALUE)
            && metadata.get(HEAD_KEY).map(String::as_str) == Some(target.head_sha())
            && metadata.get(TARGET_BRANCH_KEY).map(String::as_str) == Some(TARGET_BRANCH)
            && number(INSTALLATION_KEY) == Some(self.scope.repository.installation_id())
            && number(REPOSITORY_KEY) == Some(self.scope.repository.repository_id())
            && number(NUMBER_KEY) == Some(self.scope.pull_request.get())
            && artifact
                .source
                .as_ref()
                .and_then(|s| s.source_type.as_deref())
                == Some("github_pr_preview")
    }

    async fn current_annotation(
        &self,
        target: &forage_core::integrations::github_pr::PrTarget,
        revision: &HubspotRevision,
    ) -> anyhow::Result<Option<forage_grpc::Artifact>> {
        let annotations = self
            .forest
            .project_annotations(&self.scope.organisation, PROJECT)
            .await
            .map_err(anyhow::Error::msg)?;
        Ok(annotations.into_iter().find(|artifact| {
            self.matches_preview(target, artifact)
                && artifact.metadata.get(BASE_KEY).map(String::as_str)
                    == Some(revision.base().as_str())
                && artifact.metadata.get(CANDIDATE_KEY).map(String::as_str)
                    == Some(revision.candidate().as_str())
        }))
    }

    async fn ensure_annotation(
        &self,
        target: &forage_core::integrations::github_pr::PrTarget,
        revision: &HubspotRevision,
    ) -> anyhow::Result<bool> {
        let Some(source) = self
            .github
            .read_hubspot_plan_source(HubspotSourcePin {
                target,
                base: revision.base(),
                candidate: revision.candidate(),
            })
            .await
            .map_err(|error| anyhow::anyhow!("read HubSpot PR source: {error}"))?
        else {
            return Ok(false);
        };
        if source.head().as_str() != target.head_sha()
            || source.target_branch() != TARGET_BRANCH
            || source.base().as_str() != revision.base().as_str()
            || source.candidate().as_str() != revision.candidate().as_str()
        {
            return Ok(false);
        }
        let base = source.base().as_str().to_string();
        let candidate = source.candidate().as_str().to_string();
        let title = revision
            .title()
            .map(str::to_owned)
            .unwrap_or_else(|| format!("PR #{}", target.number()));
        let root = format!("{ENVIRONMENT}/^{DESTINATION}$/forest/terraform@1");
        let mut files = Vec::new();
        for (name, content) in source.into_files() {
            files.push((format!("{root}/{name}"), content));
        }
        files.push((
            format!("{root}/forest/config.json"),
            serde_json::to_string(&serde_json::json!({
                "env": ENVIRONMENT,
                "destination": format!("^{DESTINATION}$"),
                "destination_type": "forest/terraform@1",
                "config": null,
            }))?,
        ));
        let artifact_id = self
            .forest
            .upload_preview_files(&files)
            .await
            .map_err(anyhow::Error::msg)?;
        let current = self.current_target().await?;
        if !current.is_some_and(|(current, current_revision)| {
            current == *target && same_revision(&current_revision, revision)
        }) {
            return Ok(false);
        }
        let repository = format!(
            "{}/{}/{}",
            self.github.web_base,
            self.scope.repository.owner(),
            self.scope.repository.name()
        );
        let pr_url = format!("{repository}/pull/{}", target.number());
        let metadata = HashMap::from([
            (MARKER_KEY.to_string(), MARKER_VALUE.to_string()),
            (HEAD_KEY.to_string(), target.head_sha().to_string()),
            (BASE_KEY.to_string(), base),
            (CANDIDATE_KEY.to_string(), candidate.clone()),
            (
                INSTALLATION_KEY.to_string(),
                self.scope.repository.installation_id().to_string(),
            ),
            (
                REPOSITORY_KEY.to_string(),
                self.scope.repository.repository_id().to_string(),
            ),
            (NUMBER_KEY.to_string(), target.number().to_string()),
            (TARGET_BRANCH_KEY.to_string(), TARGET_BRANCH.to_string()),
        ]);
        self.forest
            .annotate_preview_release(
                &self.scope.organisation,
                PROJECT,
                &artifact_id,
                metadata,
                &title,
                &pr_url,
                &repository,
                &candidate,
                TARGET_BRANCH,
            )
            .await
            .map_err(anyhow::Error::msg)?;
        Ok(true)
    }

    async fn publish_annotation(
        &self,
        target: &forage_core::integrations::github_pr::PrTarget,
        annotation: &forage_grpc::Artifact,
        revision: Option<&HubspotRevision>,
        rerun: Option<NonZeroU64>,
    ) -> anyhow::Result<()> {
        let metadata = &annotation.metadata;
        let base = metadata
            .get(BASE_KEY)
            .ok_or_else(|| anyhow::anyhow!("preview annotation has no base commit"))?;
        let base_sha = CommitSha::parse(base)
            .map_err(|_| anyhow::anyhow!("preview annotation has an invalid base commit"))?;
        if let Some(revision) = revision
            && (base_sha != revision.base()
                || metadata.get(CANDIDATE_KEY).map(String::as_str)
                    != Some(revision.candidate().as_str()))
        {
            anyhow::bail!("preview annotation revision does not match the current PR");
        }
        let resolved_at = chrono::DateTime::parse_from_rfc3339(&annotation.created_at)
            .map_err(|_| anyhow::anyhow!("preview annotation has an invalid creation time"))?
            .with_timezone(&chrono::Utc);
        let summary = metadata
            .get(PLAN_SUMMARY_KEY)
            .and_then(|value| read_opaque_worker_summary(value.as_bytes()).ok());
        let (rollout_state, plan_view) = if revision.is_none() {
            (PreviewState::Stale, PlanView::Stale)
        } else {
            plan_outcome(metadata, summary.as_ref())
        };
        let organisation = ForestId::new(&self.scope.organisation)?;
        let project = ForestId::new(PROJECT)?;
        let project_ref = ProjectRef {
            organisation,
            project,
        };
        let environment = Label::new(ENVIRONMENT)?;
        let destination = Label::new(DESTINATION)?;
        let root = Some(Label::new(".")?);
        let render_scope = RenderScope {
            project: project_ref,
            environment,
            destination,
            root,
        };
        let stages = [RouteStage {
            name: Label::new(PLAN_STAGE)?,
            depends_on: &[],
            gates: &[],
        }];
        let routes = [ResolvedRoute {
            trigger: Label::new("github-pr-preview")?,
            provenance: Provenance::Project,
            pipeline: Some(Label::new(PIPELINE)?),
            disposition: RouteDisposition::Enabled(render_scope),
            stages: &stages,
        }];
        let route = RouteComparison {
            target_branch: Label::new(TARGET_BRANCH)?,
            base_sha,
            resolved_at,
            before: RouteSnapshot::NoMatch,
            candidate: RouteSnapshot::Resolved(&routes),
            registered: None,
        };
        let diff = metadata
            .get(PLAN_DIFF_KEY)
            .and_then(|json| PreviewDiff::read(json));
        let plans = [PreviewPlan {
            scope: render_scope,
            release: ForestId::new(&annotation.slug)?,
            plan: plan_view,
            diff: diff.as_ref(),
        }];
        let rollout = Rollout::Open {
            state: rollout_state,
            plans: &plans,
        };
        let rendered = render(
            target,
            &AnnotationView::Trusted {
                origin: &self.origin,
                project: project_ref,
                route: Some(route),
                rollout,
            },
        )?;
        self.publish(target, &rendered, rerun, || {
            self.publication_target_matches(target, revision)
        })
        .await
    }

    async fn publish<F: Future<Output = Result<bool, GitHubAnnotationError>>>(
        &self,
        target: &PrTarget,
        rendered: &forage_core::integrations::github_pr::RenderedAnnotation<'_>,
        rerun: Option<NonZeroU64>,
        still_current: impl Fn() -> F,
    ) -> anyhow::Result<()> {
        match self
            .github
            .publish_rollout(target, rendered, rerun, || async {
                Ok(still_current().await? && self.publication_consent().await?)
            })
            .await
        {
            Ok(()) | Err(GitHubAnnotationError::StalePublication) => Ok(()),
            Err(error) => Err(error.into()),
        }
    }

    async fn publication_consent(&self) -> Result<bool, GitHubAnnotationError> {
        self.binding_is_live().await.map_err(|_| {
            tracing::warn!("failed to check GitHub preview integration consent");
            GitHubAnnotationError::StalePublication
        })
    }
}

pub(crate) fn plan_outcome<'a>(
    metadata: &HashMap<String, String>,
    summary: Option<&'a forest_plan_summary::PublicPlanSummary>,
) -> (PreviewState, PlanView<'a>) {
    match (metadata.get(PLAN_STATE_KEY).map(String::as_str), summary) {
        (Some("ready"), Some(summary)) => (PreviewState::Ready, PlanView::Ready(summary)),
        (Some("ready"), None) => (
            PreviewState::Failed,
            PlanView::Failed(FailureReason::UnsupportedSummary),
        ),
        (Some("failed"), _) => match metadata.get(PLAN_FAILURE_KEY).map(String::as_str) {
            Some("unsupported_summary") => (
                PreviewState::Failed,
                PlanView::Failed(FailureReason::UnsupportedSummary),
            ),
            Some("timed_out") => (
                PreviewState::Failed,
                PlanView::Failed(FailureReason::TimedOut),
            ),
            Some("stale") => (PreviewState::Stale, PlanView::Stale),
            Some("unavailable") => (PreviewState::Unavailable, PlanView::Unavailable),
            _ => (
                PreviewState::Failed,
                PlanView::Failed(FailureReason::ExecutionFailed),
            ),
        },
        _ => (PreviewState::Pending, PlanView::Pending),
    }
}

fn same_revision(left: &HubspotRevision, right: &HubspotRevision) -> bool {
    left.target_branch() == right.target_branch()
        && left.base() == right.base()
        && left.head() == right.head()
        && left.candidate() == right.candidate()
}

pub(crate) enum IngestError {
    Invalid,
    Unavailable,
}

#[derive(Clone, Copy)]
enum Wake {
    Release,
    Resume,
    Observe,
    Rerun(NonZeroU64),
}

impl Wake {
    // A concurrent sweep can still be writing the previous phase. Do not
    // advance the durable cursor past the only wake for the final result.
    fn must_deliver(self) -> bool {
        matches!(self, Self::Release | Self::Rerun(_))
    }

    fn rerun(self) -> Option<NonZeroU64> {
        match self {
            Self::Rerun(id) => Some(id),
            _ => None,
        }
    }
}

pub(crate) struct PreviewWorker(pub Arc<Bot>);

impl Component for PreviewWorker {
    fn info(&self) -> ComponentInfo {
        "forage/github-pr-preview".into()
    }

    async fn run(&self, cancel: CancellationToken) -> Result<(), MadError> {
        let bot = &self.0;
        // Only signed intake can enable planning. Merged releases can resume
        // after restart from the existing preview annotation alone.
        let observed = &AtomicBool::new(false);
        let stream = run_reconnecting(
            &bot.scope.organisation,
            SUBSCRIPTION.name,
            cancel.clone(),
            || {
                SUBSCRIPTION.consume(
                    &bot.forest,
                    bot.token(),
                    &bot.scope.organisation,
                    |event| async move {
                        let github = bot.scope.wants_event(&event);
                        if github || bot.scope.wants_release(&event) {
                            let wake = if !github {
                                Wake::Release
                            } else if event.action == "check_rerequested" {
                                Wake::Rerun(
                                    event.resource_id.parse().map_err(|_| "invalid check ID")?,
                                )
                            } else {
                                observed.store(true, Ordering::Relaxed);
                                Wake::Observe
                            };
                            bot.reconcile(wake)
                                .await
                                .map_err(|_| "GitHub preview reconciliation failed".to_owned())?;
                            tracing::info!(
                                sequence = event.sequence,
                                pr = bot.scope.pull_request.get(),
                                "handled Forest GitHub preview wake"
                            );
                        }
                        Ok(())
                    },
                )
            },
        );
        let sweep = async {
            let interval = Duration::from_secs(60);
            let mut tick =
                tokio::time::interval_at(tokio::time::Instant::now() + interval, interval);
            tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
            while !cancel.is_cancelled() {
                tokio::select! {
                    _ = cancel.cancelled() => break,
                    _ = tick.tick() => {
                        let wake = if observed.load(Ordering::Relaxed) { Wake::Observe } else { Wake::Resume };
                        if bot.reconcile(wake).await.is_err() {
                            tracing::warn!("GitHub preview reconciliation deferred");
                        }
                    }
                }
            }
        };
        tokio::join!(stream, sweep);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const PILOT: &str = r#"{"organisation":"fixture","installation_id":13,"repository_id":93,"owner":"fixture-inc","repository":"demo","pull_request":59}"#;

    #[test]
    fn preview_enrolment_refuses_unsafe_scope() {
        assert!(parse_scope(PILOT).is_ok());
        assert!(parse_scope(&PILOT.replace("\"pull_request\":59", "\"pull_request\":0")).is_err());
        assert!(parse_scope(&PILOT.replace("\"fixture-inc\"", "\"fixture-inc/other\"")).is_err());
        assert!(parse_scope(&PILOT.replace("\"fixture\"", "\"foreign organisation\"")).is_err());
    }

    #[test]
    fn durable_wakes_cannot_retarget_the_configured_github_bot() {
        let scope = parse_scope(PILOT).unwrap();
        let event = forage_grpc::OrgEvent {
            organisation: "fixture".into(),
            resource_type: "github_pr_observation".into(),
            action: "pull_request".into(),
            resource_id: "59".into(),
            metadata: [
                ("installation_id".into(), "13".into()),
                ("repository_id".into(), "93".into()),
            ]
            .into(),
            ..Default::default()
        };
        assert!(scope.wants_event(&event));
        assert!(!scope.wants_event(&forage_grpc::OrgEvent {
            resource_id: "60".into(),
            ..event.clone()
        }));
        assert!(!scope.wants_event(&forage_grpc::OrgEvent {
            organisation: "other".into(),
            ..event.clone()
        }));
        assert!(!scope.wants_event(&forage_grpc::OrgEvent {
            resource_type: "approval".into(),
            ..event.clone()
        }));
        let mut other_repo = event.clone();
        other_repo
            .metadata
            .insert("repository_id".into(), "92".into());
        assert!(!scope.wants_event(&other_repo));
        let plan = forage_grpc::OrgEvent {
            action: "preview_plan_updated".into(),
            ..event
        };
        assert!(scope.wants_event(&plan));
        assert!(!scope.wants_event(&forage_grpc::OrgEvent {
            resource_id: "60".into(),
            ..plan
        }));
    }
}
