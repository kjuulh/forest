use forage_core::integrations::github_pr::{
    AppliedState, Approval, ApprovalState, MergeState, RenderedAnnotation, StageActivity,
    StageProgress,
};
use forage_core::platform::{PipelineRunStageState, ReleaseIntentState};
use forage_grpc::Artifact;

use super::*;

const DEPLOY_STAGE: &str = "deploy-hubspot";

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
        let annotations = self
            .forest
            .project_annotations(&self.scope.organisation, PROJECT)
            .await
            .map_err(anyhow::Error::msg)?;
        // A release wake alone must never enrol a PR or start a preview.
        if !annotations.iter().any(|a| self.matches_preview(&target, a)) {
            return Ok(());
        }
        let org = &self.scope.organisation;
        let intents = if annotations.iter().any(|a| matches_merge(org, merge, a)) {
            self.forest
                .get_release_intent_states_for_notifications(self.token(), org, PROJECT)
                .await
                .map_err(anyhow::Error::msg)?
        } else {
            Vec::new()
        };
        let release =
            merge_annotation(org, merge, &annotations).and_then(|a| release_status(a, &intents));
        let rendered = render_merge(
            &target,
            &self.origin,
            &self.scope.organisation,
            merge,
            release.as_ref(),
        )?;
        let current = || async { Ok(self.merge_revision().await? == Some((head, merge))) };
        let result = self.publish(&target, &rendered, None, current).await;
        // A second attempt can arrive between the check PATCH and a failed
        // comment PATCH. Repair only the typed projection already sealed by
        // the App on this exact head, never select a later attempt by order.
        if release.is_some()
            || !result.as_ref().is_err_and(|e| {
                matches!(
                    e.downcast_ref::<GitHubAnnotationError>(),
                    Some(GitHubAnnotationError::CompletedCheck)
                )
            })
        {
            return result;
        }
        let Some(summary) = self.github.completed_rollout_summary(&target).await? else {
            return result;
        };
        if let Some(view) = sealed_view(
            &target,
            &self.origin,
            org,
            merge,
            &annotations,
            &intents,
            &summary,
        )? {
            self.publish(&target, &view, None, current).await?;
        }
        Ok(())
    }
}

// The private pilot trusts Forest's recorded commit, not a webhook, title,
// branch tip, PR URL or the speculative test-merge commit. Not build attestation.
fn merge_annotation<'a>(
    org: &str,
    merge: CommitSha,
    annotations: &'a [Artifact],
) -> Option<&'a Artifact> {
    let mut matching = annotations.iter().filter(|a| matches_merge(org, merge, a));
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

fn matches_merge(org: &str, merge: CommitSha, a: &Artifact) -> bool {
    a.project
        .as_ref()
        .is_some_and(|p| p.organisation == org && p.project == PROJECT)
        && a.r#ref.as_ref().is_some_and(|r| {
            r.commit_sha == merge.as_str() && r.branch.as_deref() == Some(TARGET_BRANCH)
        })
        && a.source.as_ref().and_then(|s| s.source_type.as_deref()) != Some("github_pr_preview")
        && !a.metadata.contains_key(MARKER_KEY)
}

fn sealed_view<'a>(
    target: &'a PrTarget,
    origin: &ForestOrigin,
    org: &str,
    merge: CommitSha,
    annotations: &[Artifact],
    intents: &[ReleaseIntentState],
    summary: &str,
) -> anyhow::Result<Option<RenderedAnnotation<'a>>> {
    for a in annotations
        .iter()
        .filter(|a| !a.artifact_id.is_empty() && matches_merge(org, merge, a))
    {
        for intent in intents
            .iter()
            .filter(|i| i.project == PROJECT && i.artifact_id == a.artifact_id)
        {
            let Some(release) = attempt(a, intent) else {
                continue;
            };
            let view = render_merge(target, origin, org, merge, Some(&release))?;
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

struct Release<'a> {
    slug: &'a str,
    intent: String,
    state: MergeState,
    approved: bool,
}

fn release_status<'a>(
    annotation: &'a Artifact,
    intents: &[ReleaseIntentState],
) -> Option<Release<'a>> {
    let mut matching = intents
        .iter()
        .filter(|i| i.project == PROJECT && i.artifact_id == annotation.artifact_id);
    let intent = matching.next()?;
    if matching.next().is_some() {
        return None;
    }
    attempt(annotation, intent)
}

fn attempt<'a>(annotation: &'a Artifact, intent: &ReleaseIntentState) -> Option<Release<'a>> {
    if intent.stages.len() != 2 {
        return None;
    }
    let stage = |id: &str, kind: &str| {
        intent.stages.iter().find(|s| {
            s.stage_id == id
                && s.stage_type == kind
                && s.environment.as_deref() == Some(ENVIRONMENT)
        })
    };
    let plan = stage(PLAN_STAGE, "plan")?;
    let deploy = stage(DEPLOY_STAGE, "deploy")?;
    if plan.auto_approve != Some(false)
        || !plan.depends_on.is_empty()
        || deploy.depends_on != [PLAN_STAGE]
    {
        return None;
    }
    let plan_step = step_status(plan, intent)?;
    let deploy_step = step_status(deploy, intent)?;
    if plan.approval_status.is_some() && plan_step != Some("SUCCEEDED") {
        return None;
    }
    let approved = plan.approval_status.as_deref() == Some("APPROVED");
    let state = phase(plan, deploy, deploy_step, approved)?;
    Some(Release {
        slug: &annotation.slug,
        intent: intent.release_intent_id.clone(),
        state,
        approved,
    })
}

// No step yet is valid for a pending or refused stage. Once dispatched,
// only the exact, single HubSpot step may supply progress for that stage.
fn step_status<'a>(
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
                && step.destination_name == DESTINATION
                && step.environment == ENVIRONMENT =>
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

fn render_merge<'a>(
    target: &'a PrTarget,
    origin: &ForestOrigin,
    org: &str,
    merge_sha: CommitSha,
    release: Option<&Release<'_>>,
) -> anyhow::Result<RenderedAnnotation<'a>> {
    let project = ProjectRef {
        organisation: ForestId::new(org)?,
        project: ForestId::new(PROJECT)?,
    };
    let state = release.map_or(MergeState::AwaitingRelease, |r| r.state);
    let mut stages = Vec::new();
    if let Some(release) = release {
        let mut stage = StageProgress {
            scope: RenderScope {
                project,
                environment: Label::new(ENVIRONMENT)?,
                destination: Label::new(DESTINATION)?,
                root: Some(Label::new(".")?),
            },
            release: ForestId::new(release.slug)?,
            intent: Label::new(&release.intent)?,
            stage: ForestId::new(PLAN_STAGE)?,
            approval: None,
            activity: StageActivity::Pending,
        };
        if release.approved {
            stage.activity = StageActivity::Approved;
            stages.push(stage);
            stage.stage = ForestId::new(DEPLOY_STAGE)?;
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
                stages: &stages,
            },
        },
    )?)
}

#[cfg(test)]
mod tests;
