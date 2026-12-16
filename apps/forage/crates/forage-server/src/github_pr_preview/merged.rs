use forage_core::integrations::github_pr::{
    AppliedState, Approval, ApprovalState, MergeState, PipelineStep, RenderedAnnotation,
    StageActivity, StageProgress,
};
use forage_core::platform::{PipelineRunStageState, ReleaseIntentState};
use forage_grpc::Artifact;

use super::*;

const DEPLOY_STAGE: &str = "deploy-hubspot";

#[derive(Clone, Copy)]
pub(crate) struct Lane<'a> {
    pub project: &'a str,
    pub environment: &'a str,
    pub destination: &'a str,
    pub branch: &'a str,
    pub plan_stage: &'a str,
    pub deploy_stage: &'a str,
}

const PILOT: Lane<'static> = Lane {
    project: PROJECT,
    environment: ENVIRONMENT,
    destination: DESTINATION,
    branch: TARGET_BRANCH,
    plan_stage: PLAN_STAGE,
    deploy_stage: DEPLOY_STAGE,
};

impl Scope {
    pub(super) fn wants_release(&self, event: &forage_grpc::OrgEvent) -> bool {
        event.organisation == self.organisation
            && event.project == PROJECT
            && matches!(
                event.resource_type.as_str(),
                "approval" | "pipeline" | "release"
            )
    }
}

impl Bot {
    async fn merge_revision(
        &self,
    ) -> Result<Option<(CommitSha, CommitSha)>, GitHubAnnotationError> {
        self.github
            .hubspot_merge(&self.scope.repository, self.scope.pull_request.get())
            .await
    }

    pub(super) async fn reconcile_merge(&self) -> anyhow::Result<()> {
        let Some((head, merge)) = self.merge_revision().await? else {
            return Ok(());
        };
        let target = PrTarget::new(
            self.scope.repository.clone(),
            self.scope.pull_request.get(),
            head.as_str().into(),
            PREVIEW_GENERATION,
        )?;
        let org = &self.scope.organisation;
        // A successful plan step commits after its display. Read the step
        // first so we cannot seal a terminal check with a pre-plan snapshot.
        let intents = self
            .forest
            .get_release_intent_states_for_notifications(self.token(), org, PROJECT)
            .await
            .map_err(anyhow::Error::msg)?;
        let annotations = self
            .forest
            .project_annotations(org, PROJECT)
            .await
            .map_err(anyhow::Error::msg)?;
        // The API returns newest first. A later pending candidate must
        // not hide the last completed preview of this exact PR head.
        let mut enrolled = false;
        let mut preview = None;
        for a in &annotations {
            if self.matches_preview(&target, a) {
                enrolled = true;
                if a.metadata.get(PLAN_STATE_KEY).is_some_and(|s| s == "ready") {
                    preview = Some(a);
                    break;
                }
            }
        }
        if !enrolled {
            return Ok(());
        }
        let release = merge_annotation(&PILOT, org, merge, &annotations)
            .and_then(|a| release_status(&PILOT, a, &intents));
        let rendered = render_merge(
            &PILOT,
            &target,
            &self.origin,
            &self.scope.organisation,
            merge,
            release.as_ref(),
            preview,
        )?;
        let current = || async { Ok(self.merge_revision().await? == Some((head, merge))) };
        let result = self.publish(&target, &rendered, None, current).await;
        // A second attempt can arrive between the check PATCH and a failed
        // comment PATCH. Repair only the typed projection already sealed by
        // the App on this exact head, never select a later attempt by order.
        if !result.as_ref().is_err_and(|e| {
            matches!(
                e.downcast_ref::<GitHubAnnotationError>(),
                Some(GitHubAnnotationError::CompletedCheck)
            )
        }) {
            return result;
        }
        // An immutable result (including an older renderer's output) is
        // not retryable. Don't wedge the subscription on its event.
        if release.is_some() {
            return Ok(());
        }
        let Some(summary) = self.github.completed_rollout_summary(&target).await? else {
            return result;
        };
        if let Some(view) = sealed_view(
            &PILOT,
            &target,
            &self.origin,
            org,
            merge,
            &annotations,
            &intents,
            &summary,
            preview,
        )? {
            self.publish(&target, &view, None, current).await?;
        }
        Ok(())
    }
}

// The private pilot trusts Forest's recorded commit, not a webhook, title,
// branch tip, PR URL or the speculative test-merge commit. Not build attestation.
pub(crate) fn merge_annotation<'a>(
    lane: &Lane<'_>,
    org: &str,
    merge: CommitSha,
    annotations: &'a [Artifact],
) -> Option<&'a Artifact> {
    let mut matching = annotations
        .iter()
        .filter(|a| matches_merge(lane, org, merge, a));
    let annotation = matching.next()?;
    if matching.next().is_some()
        || annotation.artifact_id.is_empty()
        || annotations
            .iter()
            .any(|other| other.artifact_id == annotation.artifact_id && other.id != annotation.id)
    {
        return None;
    }
    Some(annotation)
}

fn matches_merge(lane: &Lane<'_>, org: &str, merge: CommitSha, a: &Artifact) -> bool {
    a.project
        .as_ref()
        .is_some_and(|p| p.organisation == org && p.project == lane.project)
        && a.r#ref.as_ref().is_some_and(|r| {
            r.commit_sha == merge.as_str() && r.branch.as_deref() == Some(lane.branch)
        })
        && a.source.as_ref().and_then(|s| s.source_type.as_deref()) != Some("github_pr_preview")
        && !a.metadata.contains_key(MARKER_KEY)
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn sealed_view<'a>(
    lane: &Lane<'_>,
    target: &'a PrTarget,
    origin: &ForestOrigin,
    org: &str,
    merge: CommitSha,
    annotations: &[Artifact],
    intents: &[ReleaseIntentState],
    summary: &str,
    preview: Option<&Artifact>,
) -> anyhow::Result<Option<RenderedAnnotation<'a>>> {
    for a in annotations
        .iter()
        .filter(|a| !a.artifact_id.is_empty() && matches_merge(lane, org, merge, a))
    {
        for intent in intents
            .iter()
            .filter(|i| i.project == lane.project && i.artifact_id == a.artifact_id)
        {
            let Some(release) = attempt(lane, a, intent) else {
                continue;
            };
            let view = render_merge(lane, target, origin, org, merge, Some(&release), preview)?;
            if view.check_summary() == summary
                && matches!(
                    view.check_state(),
                    forage_core::integrations::github_pr::CheckState::Completed(_)
                )
            {
                return Ok(Some(view));
            }
        }
    }
    Ok(None)
}

pub(crate) struct Release<'a> {
    slug: &'a str,
    plan: Option<&'a Artifact>,
    intent: String,
    state: MergeState,
    step: PipelineStep,
    approved: bool,
}

pub(crate) fn release_status<'a>(
    lane: &Lane<'_>,
    annotation: &'a Artifact,
    intents: &[ReleaseIntentState],
) -> Option<Release<'a>> {
    let mut matching = intents
        .iter()
        .filter(|i| i.project == lane.project && i.artifact_id == annotation.artifact_id);
    let intent = matching.next()?;
    if matching.next().is_some() {
        return None;
    }
    attempt(lane, annotation, intent)
}

fn attempt<'a>(
    lane: &Lane<'_>,
    annotation: &'a Artifact,
    intent: &ReleaseIntentState,
) -> Option<Release<'a>> {
    if intent.stages.len() != 2 {
        return None;
    }
    let stage = |id: &str, kind: &str| {
        intent.stages.iter().find(|s| {
            s.stage_id == id
                && s.stage_type == kind
                && s.environment.as_deref() == Some(lane.environment)
        })
    };
    let plan = stage(lane.plan_stage, "plan")?;
    let deploy = stage(lane.deploy_stage, "deploy")?;
    if plan.auto_approve != Some(false)
        || !plan.depends_on.is_empty()
        || deploy.depends_on != [lane.plan_stage]
    {
        return None;
    }
    let plan_step = step_status(lane, plan, intent)?;
    let deploy_step = step_status(lane, deploy, intent)?;
    if plan.approval_status.is_some() && plan_step != Some("SUCCEEDED") {
        return None;
    }
    let approved = plan.approval_status.as_deref() == Some("APPROVED");
    let state = phase(plan, deploy, deploy_step, approved)?;
    let step = if plan_step != Some("SUCCEEDED") {
        PipelineStep::Plan
    } else if approved
        || matches!(
            deploy.status.as_str(),
            "FAILED" | "CANCELLED" | "SUPERSEDED"
        ) && !matches!(plan.status.as_str(), "FAILED" | "CANCELLED" | "SUPERSEDED")
    {
        PipelineStep::Deploy
    } else {
        PipelineStep::Approval
    };
    Some(Release {
        slug: &annotation.slug,
        plan: (plan_step == Some("SUCCEEDED")
            && annotation
                .metadata
                .get(PLAN_STATE_KEY)
                .and_then(|s| s.strip_prefix("release:"))
                == plan.release_ids.first().map(String::as_str))
        .then_some(annotation),
        intent: intent.release_intent_id.clone(),
        state,
        step,
        approved,
    })
}

// No step yet is valid for a pending or refused stage. Once dispatched,
// only the exact, single destination step may supply progress for that stage.
fn step_status<'a>(
    lane: &Lane<'_>,
    stage: &PipelineRunStageState,
    intent: &'a ReleaseIntentState,
) -> Option<Option<&'a str>> {
    let mut steps = intent
        .steps
        .iter()
        .filter(|s| s.stage_id.as_deref() == Some(&stage.stage_id));
    match (stage.release_ids.as_slice(), steps.next()) {
        ([], None) if !matches!(stage.status.as_str(), "RUNNING" | "SUCCEEDED") => Some(None),
        ([id], Some(step))
            if steps.next().is_none()
                && step.release_id == *id
                && step.destination_name == lane.destination
                && step.environment == lane.environment =>
        {
            Some(Some(&step.status))
        }
        _ => None,
    }
}

fn phase(
    plan: &PipelineRunStageState,
    deploy: &PipelineRunStageState,
    deploy_step: Option<&str>,
    approved: bool,
) -> Option<MergeState> {
    use MergeState::*;
    let statuses = [plan.status.as_str(), deploy.status.as_str()];
    if plan.approval_status.as_deref() == Some("REJECTED") {
        return Some(Rejected);
    }
    if statuses.contains(&"SUPERSEDED") {
        return Some(Superseded);
    }
    if statuses.contains(&"FAILED") {
        return Some(Failed);
    }
    if statuses.contains(&"CANCELLED") {
        return Some(Cancelled);
    }
    if plan.approval_status.as_deref() == Some("AWAITING_APPROVAL") {
        return Some(
            if plan
                .error_message
                .as_deref()
                .is_some_and(|s| s.starts_with("stale:"))
            {
                Stale
            } else {
                WaitingForApproval
            },
        );
    }
    if !approved {
        return (deploy.status == "PENDING").then_some(Planning);
    }
    deployment_phase(&plan.status, &deploy.status, deploy_step)
}

// The coordinator can translate a cancelled step into a failed stage. Only
// its final stage decision may complete the immutable GitHub check.
fn deployment_phase(plan: &str, deploy: &str, step: Option<&str>) -> Option<MergeState> {
    use MergeState::*;
    match (deploy, step) {
        ("PENDING", _) | ("RUNNING", Some("QUEUED" | "ASSIGNED")) => Some(Approved),
        ("RUNNING", Some("RUNNING")) => Some(Applying),
        ("RUNNING", Some("SUCCEEDED" | "FAILED" | "TIMED_OUT" | "CANCELLED" | "SUPERSEDED")) => {
            Some(Finalizing)
        }
        ("SUCCEEDED", Some("SUCCEEDED")) if plan == "SUCCEEDED" => Some(Succeeded),
        _ => None,
    }
}

struct Plan {
    summary: forest_plan_summary::PublicPlanSummary,
    diff: Option<PreviewDiff>,
}

impl Plan {
    fn read(annotation: &Artifact) -> Option<Self> {
        let metadata = &annotation.metadata;
        Some(Self {
            summary: read_opaque_worker_summary(metadata.get(PLAN_SUMMARY_KEY)?.as_bytes()).ok()?,
            diff: metadata
                .get(PLAN_DIFF_KEY)
                .and_then(|value| PreviewDiff::read(value)),
        })
    }

    fn view<'a>(&'a self, scope: RenderScope<'a>, release: ForestId<'a>) -> PreviewPlan<'a> {
        PreviewPlan {
            scope,
            release,
            plan: PlanView::Ready(&self.summary),
            diff: self.diff.as_ref(),
        }
    }
}

pub(crate) fn render_merge<'a>(
    lane: &Lane<'_>,
    target: &'a PrTarget,
    origin: &ForestOrigin,
    org: &str,
    merge_sha: CommitSha,
    release: Option<&Release<'_>>,
    preview: Option<&Artifact>,
) -> anyhow::Result<RenderedAnnotation<'a>> {
    let project = ProjectRef {
        organisation: ForestId::new(org)?,
        project: ForestId::new(lane.project)?,
    };
    let state = release.map_or(MergeState::AwaitingRelease, |r| r.state);
    let scope = RenderScope {
        project,
        environment: Label::new(lane.environment)?,
        destination: Label::new(lane.destination)?,
        root: Some(Label::new(".")?),
    };
    let previous = preview.and_then(|a| Some((Plan::read(a)?, ForestId::new(&a.slug).ok()?)));
    let saved = release.and_then(|r| r.plan).and_then(Plan::read);
    let mut plan = None;
    let mut stages = Vec::new();
    if let Some(release) = release {
        let slug = ForestId::new(release.slug)?;
        plan = saved.as_ref().map(|p| p.view(scope, slug));
        if plan.is_none() && state != MergeState::Planning {
            plan = Some(PreviewPlan {
                scope,
                release: slug,
                plan: PlanView::Unavailable,
                diff: None,
            });
        }
        let mut stage = StageProgress {
            scope,
            release: slug,
            intent: Label::new(&release.intent)?,
            stage: ForestId::new(lane.plan_stage)?,
            approval: None,
            activity: StageActivity::Pending,
        };
        if release.approved {
            stage.activity = StageActivity::Approved;
            stages.push(stage);
            stage.stage = ForestId::new(lane.deploy_stage)?;
        }
        stage.activity = match state {
            MergeState::WaitingForApproval => {
                stage.approval = Some(Approval {
                    eligible: &[],
                    notified: &[],
                    state: ApprovalState::Waiting {
                        review_stage: stage.stage,
                    },
                });
                StageActivity::Pending
            }
            MergeState::Stale => StageActivity::Plan(PlanView::Stale),
            MergeState::Rejected => StageActivity::Rejected,
            MergeState::Superseded => StageActivity::Superseded,
            MergeState::Cancelled => StageActivity::Cancelled,
            MergeState::Failed => StageActivity::Failed {
                reason: FailureReason::ExecutionFailed,
                partial_receipts: &[],
            },
            MergeState::Applying => StageActivity::Applying,
            MergeState::Succeeded => StageActivity::Applied {
                counts: None,
                state: AppliedState::Unknown,
            },
            _ => StageActivity::Pending,
        };
        stages.push(stage);
    }
    Ok(render(
        target,
        &AnnotationView::Trusted {
            origin,
            project,
            route: None,
            rollout: Rollout::Merged {
                merge_sha,
                state,
                step: release.map_or(PipelineStep::Plan, |r| r.step),
                stages: &stages,
                plans: plan.as_slice(),
                preview: previous.as_ref().map(|(p, slug)| p.view(scope, *slug)),
            },
        },
    )?)
}

#[cfg(test)]
mod tests;
