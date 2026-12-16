use std::future::Future;

use anyhow::Context;
use forest_grpc_interface::{PipelineStageUpdate, release_service_server::ReleaseService, *};

#[derive(sqlx::FromRow)]
struct PlanOutputRow {
    destination_id: Uuid,
    plan_output: Option<String>,
    status: String,
    destination_name: String,
}
use futures::StreamExt;
use tokio::sync::mpsc;
use tokio_stream::wrappers::ReceiverStream;
use tonic::Response;
use uuid::Uuid;

use forest_domain::{
    release_logs,
    release_pipelines::{ApprovalStatus, PipelineStages, StageConfig, StageStates},
    terraform_output_values,
    triggers::AnnotationMatchData,
};
use forest_features::{EvaluateTriggers, UpdateProject};
use forest_grpc_mapping::projects as projects_wire;

use crate::{
    actor::Actor,
    destination_services::DestinationServicesState,
    destinations::logger::DestinationLogger,
    grpc::{artifacts::GrpcErrorExt, authorize},
    persistence::projections::release_intent_lookup::last_notice,
    queries::get_release_intent::committed_receipt,
    queries::release_intent_display::{
        PolicyBlockerCache, ReleaseIntentDisplayState, intent_to_stage_states, plan_wait,
        release_policy_blocker, show_plan_wait, stage_def_to_type_fields, stage_status_to_proto,
    },
    services::{
        artifact_staging_registry::ArtifactStagingRegistryState,
        destination_registry::DestinationRegistryState,
        event_bus::{EventBusState, EventPayload},
        notification_registry::{NotificationRegistryState, ReleaseContext as NotifReleaseContext},
        org_rules::OrgRuleSetRegistryState,
        policy::{PolicyRegistryState, PolicyType},
        release_author,
        release_event_store::{
            EventPayload as ReleaseEventPayload, ReleaseEventStoreState, ReleaseEventType,
        },
        release_logs_registry::{LogChannel, ReleaseLogsRegistryState},
        release_owner,
        release_pipeline::ReleasePipelineRegistryState,
        release_registry::{
            self, ReleaseAnnotation, ReleaseDestination, ReleaseItem, ReleaseRegistryState,
        },
        users::UserServiceState,
    },
    state::State,
};

pub struct ReleaseServer {
    pub state: State,
    pub features: ReleaseFeatures,
}

pub struct ReleaseFeatures {
    pub evaluate: EvaluateTriggers,
    pub update_project: UpdateProject,
}

impl ReleaseServer {
    async fn check_release_branch_policy(
        &self,
        artifact_id: Uuid,
        project_id: &Uuid,
        destinations: &[String],
        environments: &[String],
        branch: Option<&str>,
    ) -> Result<(), tonic::Status> {
        let mut target_envs = environments.to_vec();
        let destination_envs = self
            .state
            .policy_registry()
            .environments_of_destinations(project_id, destinations)
            .await
            .context("resolve the environments of the requested destinations")
            .to_internal_error()?;
        for env in destination_envs {
            if !target_envs.contains(&env) {
                target_envs.push(env);
            }
        }

        for env in &target_envs {
            let evaluations = self
                .state
                .policy_registry()
                .evaluate_for_environment(project_id, env, branch, None, Some(&artifact_id))
                .await
                .context("evaluate release policies")
                .to_internal_error()?;

            for eval in &evaluations {
                if !eval.passed && eval.policy_type == PolicyType::BranchRestriction {
                    return Err(tonic::Status::failed_precondition(format!(
                        "blocked by policy '{}': {}",
                        eval.policy_name, eval.reason
                    )));
                }
            }
        }
        Ok(())
    }

    fn projection_receipt(&self, intent_id: Uuid, event: &mire::RecordedEvent) -> Option<String> {
        use crate::domains::release_intent_display::{DisplayNotice, stream_id};
        if event.stream_id != stream_id(intent_id) {
            return None;
        }
        let DisplayNotice::IntentDisplayChanged(key) =
            serde_json::from_value(event.data.clone()).ok()?
        else {
            return None;
        };
        Some(committed_receipt(
            &self.state.config.access_token_secret_key,
            key,
            event.stream_version,
            event.into(),
        ))
    }

    async fn created_projection_receipt(&self, id: Uuid) -> Option<String> {
        // A direct release also commits step writes after creating the intent.
        // Read the latest committed notice only after those writes return.
        match tokio::time::timeout(std::time::Duration::from_millis(250), async {
            let mut conn = self.state.db.acquire().await?;
            last_notice(&mut conn, id).await
        })
        .await
        {
            Ok(Ok(Some(event))) => self.projection_receipt(id, &event),
            _ => None,
        }
    }
}

#[async_trait::async_trait]
impl ReleaseService for ReleaseServer {
    async fn annotate_release(
        &self,
        request: tonic::Request<AnnotateReleaseRequest>,
    ) -> std::result::Result<tonic::Response<AnnotateReleaseResponse>, tonic::Status> {
        tracing::debug!("annotate release");

        let actor = authorize::extract_actor(&request)?;
        let mut req = request.into_inner();

        let slug = petname::petname(3, "-").expect("to be able to generate slug");

        let proj = req
            .project
            .context("no project found")
            .to_internal_error()?;

        authorize::require_org_access(
            &self.state.db,
            &actor,
            &proj.organisation,
            authorize::OrgRole::Member,
        )
        .await?;

        let artifact_id = req
            .artifact_id
            .parse::<uuid::Uuid>()
            .context("artifact id")
            .to_internal_error()?;

        authorize::require_artifact_annotatable(&self.state.db, artifact_id, &proj.organisation)
            .await?;

        let mut source: release_registry::Source = req
            .source
            .map(|s| s.into())
            .context("source is required")
            .to_internal_error()?;

        match &actor {
            Actor::User { user_id } => source.user_id = Some(user_id.to_string()),
            Actor::App { app_id, .. } => source.user_id = Some(app_id.to_string()),
            Actor::ServiceAccount { service_account_id } => {
                source.user_id = Some(service_account_id.to_string())
            }
        }

        use forest_domain::pr_preview::{MARKER_KEY, MARKER_VALUE, PullRequestPreview};
        let kind = source.source_type.as_deref();
        if matches!(kind, Some("github_push" | "github_pull_request"))
            && !matches!(actor, Actor::ServiceAccount { .. })
        {
            return Err(tonic::Status::permission_denied(
                "GitHub annotations require a service account",
            ));
        }
        // Persist the proposal before evaluating triggers: even an unmatched
        // or blocked annotation must never become an ordinary upload.
        if kind == Some("github_pull_request") {
            req.metadata.insert(MARKER_KEY.into(), MARKER_VALUE.into());
            PullRequestPreview::from_metadata(&req.metadata)
                .map_err(tonic::Status::invalid_argument)?;
        } else if req.metadata.contains_key(MARKER_KEY) {
            return Err(tonic::Status::invalid_argument(
                "reserved pull request marker",
            ));
        }
        release_author::strip_server_owned(&mut req.metadata);

        match release_author::DetectedAuthor::from_metadata(&req.metadata) {
            Some(detected) => {
                let resolved = release_author::resolve(&self.state.user_service(), &detected).await;

                tracing::info!(
                    origin = detected.origin.as_deref().unwrap_or("?"),
                    linked = ?resolved.how,
                    author = resolved.username.as_deref().unwrap_or("?"),
                    "attributed release to the detected commit author"
                );

                source.username = resolved.username;
                source.email = resolved.email;

                if let Some(user_id) = resolved.user_id {
                    source.user_id = Some(user_id.clone());
                    req.metadata
                        .insert(release_author::META_RESOLVED_USER_ID.to_string(), user_id);
                    if let Some(linked_by) = resolved.how.as_meta() {
                        req.metadata.insert(
                            release_author::META_LINKED_BY.to_string(),
                            linked_by.to_string(),
                        );
                    }
                }
            }

            None => {
                if let Actor::User { user_id } = &actor {
                    let user = self
                        .state
                        .user_service()
                        .get_user(*user_id)
                        .await
                        .to_internal_error()?
                        .ok_or_else(|| {
                            tonic::Status::internal("authenticated user not found in DB")
                        })?;
                    source.username = Some(user.username);
                    source.email = user.emails.into_iter().next().map(|e| e.email);
                }
            }
        }
        let art_context: release_registry::ArtifactContext = req
            .context
            .map(|s| s.into())
            .context("context is required")
            .to_internal_error()?;
        let reference: release_registry::Reference = req
            .r#ref
            .map(|r| r.into())
            .context("ref is required")
            .to_internal_error()?;

        let deployment_files = self
            .state
            .artifact_staging_registry()
            .get_artifact_files(&artifact_id, Some("deployment"))
            .await
            .context("read the deployment files for this artifact")
            .to_internal_error()?;

        let deployment_files: Vec<(std::path::PathBuf, String)> = deployment_files
            .into_iter()
            .map(|f| (std::path::PathBuf::from(f.file_name), f.content))
            .collect();

        let deployment_items =
            crate::services::destination_selector::parse_declaration(&deployment_files)
                .to_internal_error()?;

        let artifact = self
            .state
            .release_registry()
            .annotate(
                &artifact_id,
                &slug,
                &req.metadata,
                &source,
                &art_context,
                &proj.organisation,
                &proj.project,
                &reference,
                &actor,
                &deployment_items,
            )
            .await
            .map_err(|error| {
                match error.downcast_ref::<forest_domain::direct_route::ReleaseRefused>() {
                    Some(reason) => tonic::Status::invalid_argument(reason.0),
                    None => {
                        tracing::error!(%error, "annotation could not be recorded");
                        tonic::Status::internal("could not record release annotation")
                    }
                }
            })?;
        let artifact_id = artifact.artifact_id;
        let replay = slug != artifact.slug;
        let slug = &artifact.slug;
        if replay
            && forest_persistence::repositories::release_intents::triggered_pipeline(
                &mut *self
                    .state
                    .db
                    .acquire()
                    .await
                    .context("acquire for trigger replay")
                    .to_internal_error()?,
                artifact.id,
            )
            .await
            .context("read previous pipeline")
            .to_internal_error()?
            .is_some()
        {
            return Ok(Response::new(AnnotateReleaseResponse {
                artifact: Some(artifact.into()),
            }));
        }

        if !replay
            && let Err(e) = self
                .state
                .notification_registry()
                .create_notification(
                    "RELEASE_ANNOTATED",
                    &format!("Release pending: {}/{}", &proj.organisation, &proj.project),
                    &format!(
                        "Artifact {} annotated in {}/{} — awaiting release",
                        slug, &proj.organisation, &proj.project
                    ),
                    &proj.organisation,
                    &proj.project,
                    &NotifReleaseContext {
                        slug: Some(slug.clone()),
                        artifact_id: Some(artifact_id.to_string()),
                        source_username: source.username.clone(),
                        source_email: source.email.clone(),
                        source_user_id: release_owner::personal_recipient_id(
                            &req.metadata,
                            source.user_id.as_deref(),
                            Some(actor.actor_type()),
                        ),
                        source_attribution: release_owner::personal_recipient_attribution(
                            &req.metadata,
                            source.user_id.as_deref(),
                            Some(actor.actor_type()),
                        ),
                        source_type: source.source_type.clone(),
                        run_url: source.run_url.clone(),
                        commit_sha: Some(reference.commit_sha.clone()),
                        commit_branch: reference.commit_branch.clone(),
                        commit_message: reference.commit_message.clone(),
                        version: reference.version.clone(),
                        repo_url: reference.repo_url.clone(),
                        context_title: Some(art_context.title.clone()),
                        context_description: art_context.description.clone(),
                        context_web: art_context.web.clone(),
                        context_pr: art_context.pr.clone(),
                        ..Default::default()
                    },
                )
                .await
        {
            tracing::warn!("failed to create annotation notification: {e:#}");
        }

        if !replay {
            self.state
                .event_bus()
                .emit(EventPayload {
                    organisation: proj.organisation.clone(),
                    project: proj.project.clone(),
                    resource_type: "artifact",
                    action: "created",
                    resource_id: artifact_id.to_string(),
                    metadata: [("slug".into(), slug.clone())].into(),
                })
                .await;
        }

        if req.annotation_only {
            tracing::debug!("annotation_only=true, skipping trigger evaluation");
            return Ok(Response::new(AnnotateReleaseResponse {
                artifact: Some(artifact.into()),
            }));
        }

        if let Err(refused) =
            authorize::require_artifact_release(&self.state.db, &actor, artifact_id).await
        {
            tracing::warn!(
                %artifact_id,
                "skipping trigger evaluation, the caller may not release this artifact: {}",
                refused.message()
            );
            return Ok(Response::new(AnnotateReleaseResponse {
                artifact: Some(artifact.into()),
            }));
        }

        let reference = &artifact.reference;
        let match_data = AnnotationMatchData {
            branch: reference.commit_branch.clone(),
            title: artifact.context.title.clone(),
            author: artifact.source.username.clone(),
            commit_message: reference.commit_message.clone(),
            source_type: artifact.source.source_type.clone(),
        };

        tracing::debug!(
            branch = ?match_data.branch,
            title = %match_data.title,
            "evaluating triggers for annotation"
        );

        let project_id = self
            .state
            .release_registry()
            .get_project_id(&proj.organisation, &proj.project)
            .await;

        let project_id = match project_id {
            Ok(id) => id,
            Err(e) => {
                tracing::warn!("failed to resolve project for trigger evaluation: {e:#}");
                return Err(tonic::Status::unavailable(
                    "project lookup failed; retry annotation",
                ));
            }
        };

        match self
            .features
            .evaluate
            .handle(&project_id, &match_data)
            .await
        {
            Ok(trigger_matches) => {
                tracing::debug!(count = trigger_matches.len(), "triggers evaluated");
                for trigger_match in trigger_matches {
                    let branch = reference.commit_branch.as_deref();
                    let mut blocked = false;
                    for env in &trigger_match.target_environments {
                        let evals = match self
                            .state
                            .policy_registry()
                            .evaluate_for_environment(&project_id, env, branch, None, None)
                            .await
                        {
                            Ok(evals) => evals,
                            Err(e) => {
                                tracing::error!(
                                    trigger = %trigger_match.trigger_name,
                                    env = %env,
                                    "trigger blocked, policies could not be evaluated: {e:#}"
                                );
                                return Err(tonic::Status::unavailable(
                                    "policy lookup failed; retry annotation",
                                ));
                            }
                        };
                        for eval in &evals {
                            if !eval.passed && eval.policy_type == PolicyType::BranchRestriction {
                                tracing::info!(
                                    trigger = %trigger_match.trigger_name,
                                    policy = %eval.policy_name,
                                    env = %env,
                                    "trigger blocked by policy: {}",
                                    eval.reason,
                                );
                                blocked = true;
                                break;
                            }
                        }
                        if blocked {
                            break;
                        }
                    }
                    if blocked {
                        continue;
                    }

                    tracing::info!(
                        trigger = %trigger_match.trigger_name,
                        org = %proj.organisation,
                        project = %proj.project,
                        "trigger matched, triggering release"
                    );

                    match self
                        .state
                        .release_registry()
                        .release(
                            &artifact_id,
                            trigger_match.target_destinations,
                            trigger_match.target_environments,
                            &actor,
                            &self.state.release_event_store(),
                            trigger_match.force_release,
                            release_registry::Routing::Trigger(trigger_match.use_pipeline),
                            &self.state.release_pipeline_registry(),
                        )
                        .await
                    {
                        Ok(created) => {
                            tracing::info!(
                                trigger = %trigger_match.trigger_name,
                                intent_id = %created.release_intent_id,
                                destinations = created.releases.len(),
                                "trigger fired successfully"
                            );
                            self.notify_release_started(&artifact_id, &created).await;
                            if trigger_match.use_pipeline {
                                let _ = self
                                    .state
                                    .nats
                                    .publish(
                                        "forest.intent.evaluate",
                                        created.release_intent_id.to_string().into(),
                                    )
                                    .await;
                            }
                        }
                        Err(e) => {
                            tracing::warn!(
                                trigger = %trigger_match.trigger_name,
                                "trigger release failed: {e:#}"
                            );
                            if e.downcast_ref::<sqlx::Error>().is_some() {
                                return Err(tonic::Status::unavailable(
                                    "trigger release failed; retry annotation",
                                ));
                            }
                        }
                    }
                }
            }
            Err(e) => {
                tracing::warn!("failed to evaluate triggers: {e:#}");
                return Err(tonic::Status::unavailable(
                    "trigger evaluation failed; retry annotation",
                ));
            }
        }
        Ok(Response::new(AnnotateReleaseResponse {
            artifact: Some(artifact.into()),
        }))
    }

    async fn get_artifact_by_slug(
        &self,
        request: tonic::Request<GetArtifactBySlugRequest>,
    ) -> std::result::Result<tonic::Response<GetArtifactBySlugResponse>, tonic::Status> {
        tracing::debug!("get artifact by slug");
        let actor = authorize::extract_actor(&request)?;
        let req = request.into_inner();

        let release_annotation = self
            .state
            .release_registry()
            .get_release_annotation_by_slug(&req.slug)
            .await
            .context("get release annotation by slug")
            .to_internal_error()?;

        authorize::require_org_access(
            &self.state.db,
            &actor,
            &release_annotation.project.organisation,
            authorize::OrgRole::Member,
        )
        .await?;

        Ok(Response::new(GetArtifactBySlugResponse {
            artifact: Some(release_annotation.into()),
        }))
    }
    async fn get_artifacts_by_project(
        &self,
        request: tonic::Request<GetArtifactsByProjectRequest>,
    ) -> std::result::Result<tonic::Response<GetArtifactsByProjectResponse>, tonic::Status> {
        tracing::debug!("get artifact by project");
        let actor = authorize::extract_actor(&request)?;
        let req = request.into_inner();

        let project = req
            .project
            .ok_or(anyhow::anyhow!("project is required"))
            .to_internal_error()?;

        authorize::require_org_access(
            &self.state.db,
            &actor,
            &project.organisation,
            authorize::OrgRole::Member,
        )
        .await?;

        let release_annotation = self
            .state
            .release_registry()
            .get_release_annotation_by_project(&project.organisation, &project.project)
            .await
            .context("get release annotation by project")
            .to_internal_error()?;

        Ok(Response::new(GetArtifactsByProjectResponse {
            artifact: release_annotation.into_iter().map(|r| r.into()).collect(),
        }))
    }

    async fn report_release_failed(
        &self,
        request: tonic::Request<ReportReleaseFailedRequest>,
    ) -> std::result::Result<tonic::Response<ReportReleaseFailedResponse>, tonic::Status> {
        tracing::debug!("report release failed");

        let actor = authorize::extract_actor(&request)?;
        let req = request.into_inner();

        if req.reason.trim().is_empty() {
            return Err(tonic::Status::invalid_argument(
                "reason is required — a failure with nothing to say is noise",
            ));
        }

        let destinations: Vec<String> = req.destination.clone().into_iter().collect();
        let environments: Vec<String> = req.environment.clone().into_iter().collect();

        if destinations.is_empty() && environments.is_empty() {
            return Err(tonic::Status::invalid_argument(
                "a destination or an environment is required — the failed release has to be recorded against the destination it was headed for",
            ));
        }

        let annotation = self
            .state
            .release_registry()
            .get_release_annotation_by_slug(&req.slug)
            .await
            .context("get release annotation by slug")
            .to_internal_error()?;

        authorize::require_artifact_release(&self.state.db, &actor, annotation.artifact_id).await?;

        let created = self
            .state
            .release_registry()
            .release_failed(
                &annotation.artifact_id,
                destinations,
                environments,
                &actor,
                &self.state.release_event_store(),
                &req.reason,
            )
            .await
            .context("record failed release")
            .to_internal_error()?;

        let dest_names: Vec<String> = created
            .releases
            .iter()
            .map(|r| r.destination.clone())
            .collect();
        let dest_envs: Vec<String> = created
            .releases
            .iter()
            .map(|r| r.environment.clone())
            .collect();

        let ann_ctx = self
            .state
            .release_registry()
            .get_annotation_context(&annotation.artifact_id)
            .await
            .ok();

        if let Err(e) = self
            .state
            .notification_registry()
            .create_notification(
                "RELEASE_FAILED",
                &format!(
                    "Release failed: {}/{}",
                    &created.organisation, &created.project
                ),
                &format!("Release {} failed: {}", req.slug, req.reason),
                &created.organisation,
                &created.project,
                &NotifReleaseContext {
                    slug: Some(req.slug.clone()),
                    artifact_id: Some(annotation.artifact_id.to_string()),
                    release_intent_id: Some(created.release_intent_id.to_string()),
                    destination: dest_names.first().cloned(),
                    environment: dest_envs.first().cloned(),
                    destination_count: dest_names.len() as i32,
                    error_message: Some(req.reason.clone()),
                    source_username: ann_ctx.as_ref().and_then(|a| a.source.username.clone()),
                    source_email: ann_ctx.as_ref().and_then(|a| a.source.email.clone()),
                    source_user_id: ann_ctx.as_ref().and_then(|a| a.personal_recipient()),
                    source_attribution: ann_ctx
                        .as_ref()
                        .and_then(|a| a.personal_recipient_attribution()),
                    source_type: ann_ctx.as_ref().and_then(|a| a.source.source_type.clone()),
                    run_url: ann_ctx.as_ref().and_then(|a| a.source.run_url.clone()),
                    commit_sha: ann_ctx.as_ref().map(|a| a.reference.commit_sha.clone()),
                    commit_branch: ann_ctx
                        .as_ref()
                        .and_then(|a| a.reference.commit_branch.clone()),
                    commit_message: ann_ctx
                        .as_ref()
                        .and_then(|a| a.reference.commit_message.clone()),
                    version: ann_ctx.as_ref().and_then(|a| a.reference.version.clone()),
                    repo_url: ann_ctx.as_ref().and_then(|a| a.reference.repo_url.clone()),
                    context_title: ann_ctx.as_ref().map(|a| a.context.title.clone()),
                    context_description: ann_ctx
                        .as_ref()
                        .and_then(|a| a.context.description.clone()),
                    context_web: ann_ctx.as_ref().and_then(|a| a.context.web.clone()),
                    context_pr: ann_ctx.as_ref().and_then(|a| a.context.pr.clone()),
                },
            )
            .await
        {
            tracing::warn!("failed to create release failed notification: {e:#}");
        }

        self.state
            .event_bus()
            .emit(EventPayload {
                organisation: created.organisation.clone(),
                project: created.project.clone(),
                resource_type: "release",
                action: "failed",
                resource_id: created.release_intent_id.to_string(),
                metadata: [
                    ("slug".into(), req.slug.clone()),
                    ("reason".into(), req.reason.clone()),
                    ("destinations".into(), dest_names.join(",")),
                ]
                .into(),
            })
            .await;

        Ok(Response::new(ReportReleaseFailedResponse {}))
    }

    async fn release(
        &self,
        request: tonic::Request<ReleaseRequest>,
    ) -> std::result::Result<tonic::Response<ReleaseResponse>, tonic::Status> {
        tracing::debug!("release");

        let actor = authorize::extract_actor(&request)?;
        let req = request.into_inner();

        let artifact_id: uuid::Uuid = req
            .artifact_id
            .parse()
            .context("artifact id")
            .to_internal_error()?;

        authorize::require_artifact_release(&self.state.db, &actor, artifact_id).await?;

        let ann_ctx_for_policy = self
            .state
            .release_registry()
            .get_annotation_context(&artifact_id)
            .await
            .context("load the artifact annotation for release policies")
            .to_internal_error()?;
        let branch_for_policy = ann_ctx_for_policy.reference.commit_branch;

        let project_id = self
            .state
            .release_registry()
            .get_project_id_from_artifact(&artifact_id)
            .await
            .context("load the artifact project for release policies")
            .to_internal_error()?;
        self.check_release_branch_policy(
            artifact_id,
            &project_id,
            &req.destinations,
            &req.environments,
            branch_for_policy.as_deref(),
        )
        .await?;

        let created = self
            .state
            .release_registry()
            .release(
                &artifact_id,
                req.destinations,
                req.environments,
                &actor,
                &self.state.release_event_store(),
                req.force,
                release_registry::Routing::Explicit(req.use_pipeline),
                &self.state.release_pipeline_registry(),
            )
            .await
            .context("release")
            .to_internal_error()?;

        let dest_names: Vec<String> = created
            .releases
            .iter()
            .map(|r| r.destination.clone())
            .collect();

        self.notify_release_started(&artifact_id, &created).await;

        self.state
            .event_bus()
            .emit(EventPayload {
                organisation: created.organisation.clone(),
                project: created.project.clone(),
                resource_type: "release",
                action: "created",
                resource_id: created.release_intent_id.to_string(),
                metadata: [("destinations".into(), dest_names.join(","))].into(),
            })
            .await;

        if !created.activated_stages.is_empty() || req.use_pipeline {
            let _ = self
                .state
                .nats
                .publish(
                    "forest.intent.evaluate",
                    created.release_intent_id.to_string().into(),
                )
                .await;
        }

        let intents: Vec<ReleaseIntent> = if created.releases.is_empty() {
            vec![ReleaseIntent {
                release_intent_id: created.release_intent_id.to_string(),
                destination: String::new(),
                environment: String::new(),
            }]
        } else {
            created
                .releases
                .into_iter()
                .map(|r| ReleaseIntent {
                    release_intent_id: created.release_intent_id.to_string(),
                    destination: r.destination,
                    environment: r.environment,
                })
                .collect()
        };

        let projection_receipt = self
            .created_projection_receipt(created.release_intent_id)
            .await;
        Ok(Response::new(ReleaseResponse {
            intents,
            projection_receipt,
        }))
    }

    async fn validate_release(
        &self,
        request: tonic::Request<ValidateReleaseRequest>,
    ) -> std::result::Result<tonic::Response<ValidateReleaseResponse>, tonic::Status> {
        tracing::debug!("validate release");
        let actor = authorize::extract_actor(&request)?;
        let req = request.into_inner();
        let artifact_id: Uuid = req
            .artifact_id
            .parse()
            .map_err(|_| tonic::Status::invalid_argument("invalid artifact id"))?;
        authorize::require_artifact_release(&self.state.db, &actor, artifact_id).await?;

        let annotation = self
            .state
            .release_registry()
            .get_annotation_context(&artifact_id)
            .await
            .context("load the artifact annotation for validation policies")
            .to_internal_error()?;
        let project_id = self
            .state
            .release_registry()
            .get_project_id_from_artifact(&artifact_id)
            .await
            .context("load the artifact project for validation policies")
            .to_internal_error()?;
        self.check_release_branch_policy(
            artifact_id,
            &project_id,
            &req.destinations,
            &req.environments,
            annotation.reference.commit_branch.as_deref(),
        )
        .await?;
        if self.state.in_process_disabled() {
            return Err(tonic::Status::failed_precondition(
                "validation requires in-process Terraform execution; --disable-in-process is set",
            ));
        }
        let drain = self
            .state
            .release_drain()
            .context("validation requires the serving release drain")
            .to_internal_error()?;
        let _validation_slot = self.state.try_acquire_validation_slot().ok_or_else(|| {
            tonic::Status::resource_exhausted("validation capacity is exhausted; retry later")
        })?;
        let _tracked = drain
            .begin_tracked_claim()
            .await
            .map_err(|refusal| tonic::Status::failed_precondition(refusal.to_string()))?;

        let created = self
            .state
            .release_registry()
            .release_validation(
                &artifact_id,
                req.destinations,
                req.environments,
                &actor,
                &self.state.release_event_store(),
                &self.state.release_pipeline_registry(),
            )
            .await
            .context("prepare validation release")
            .to_internal_error()?;
        let release_intent_id = created.release_intent_id;
        let project = created.project.clone();
        let release = created
            .releases
            .into_iter()
            .next()
            .context("validation release was not created")
            .to_internal_error()?;

        let event_store = self.state.release_event_store();
        let destination = match self
            .state
            .destination_registry()
            .get(&release.destination_id)
            .await
        {
            Ok(Some(destination)) => destination,
            Ok(None) => {
                return Err(tonic::Status::not_found(
                    "validation destination disappeared",
                ));
            }
            Err(error) => {
                tracing::error!(
                    release_id = %release.release_id,
                    error = %error,
                    "failed to load validation destination"
                );
                return Err(tonic::Status::internal("load validation destination"));
            }
        };
        let services = self.state.destination_services();
        let service = services.get_destination(
            &destination.destination_type.organisation,
            &destination.destination_type.name,
            destination.destination_type.version,
        );
        let Some(service) = service else {
            let message = "validation destination type is unavailable".to_string();
            let _ = event_store
                .emit_event(
                    release.release_id,
                    ReleaseEventType::Failed,
                    ReleaseEventPayload {
                        error_message: Some(message.clone()),
                        ..Default::default()
                    },
                    None,
                )
                .await;
            return Ok(Response::new(ValidateReleaseResponse {
                release_intent_id: release_intent_id.to_string(),
                release_id: release.release_id.to_string(),
                valid: false,
                error_count: 0,
                warning_count: 0,
                error_message: Some(message),
            }));
        };

        let release_item = ReleaseItem {
            id: release.release_id,
            release_intent_id,
            artifact: artifact_id,
            project_id,
            destination_id: release.destination_id,
            status: "VALIDATING".into(),
            project,
        };
        let logger =
            DestinationLogger::new(release_item.clone(), self.state.release_logs_registry());
        let result = drain
            .run_release(run_validation_with_heartbeat(
                service.validate(&logger, &release_item, &destination),
                &event_store,
                release.release_id,
                std::time::Duration::from_secs(30),
            ))
            .await;

        let response = match result {
            Ok(report) if report.valid => {
                event_store
                    .emit_event(
                        release.release_id,
                        ReleaseEventType::Succeeded,
                        ReleaseEventPayload::default(),
                        None,
                    )
                    .await
                    .context("complete validation release")
                    .to_internal_error()?;
                ValidateReleaseResponse {
                    release_intent_id: release_intent_id.to_string(),
                    release_id: release.release_id.to_string(),
                    valid: true,
                    error_count: report.error_count,
                    warning_count: report.warning_count,
                    error_message: None,
                }
            }
            Ok(report) => {
                let message = format!(
                    "terraform validation failed: {} errors, {} warnings",
                    report.error_count, report.warning_count
                );
                event_store
                    .emit_event(
                        release.release_id,
                        ReleaseEventType::Failed,
                        ReleaseEventPayload {
                            error_message: Some(message.clone()),
                            ..Default::default()
                        },
                        None,
                    )
                    .await
                    .context("fail validation release")
                    .to_internal_error()?;
                ValidateReleaseResponse {
                    release_intent_id: release_intent_id.to_string(),
                    release_id: release.release_id.to_string(),
                    valid: false,
                    error_count: report.error_count,
                    warning_count: report.warning_count,
                    error_message: Some(message),
                }
            }
            Err(error) => {
                let message = format!("{error:#}");
                event_store
                    .emit_event(
                        release.release_id,
                        ReleaseEventType::Failed,
                        ReleaseEventPayload {
                            error_message: Some(message.clone()),
                            ..Default::default()
                        },
                        None,
                    )
                    .await
                    .context("fail validation release")
                    .to_internal_error()?;
                ValidateReleaseResponse {
                    release_intent_id: release_intent_id.to_string(),
                    release_id: release.release_id.to_string(),
                    valid: false,
                    error_count: 0,
                    warning_count: 0,
                    error_message: Some(message),
                }
            }
        };
        Ok(Response::new(response))
    }

    type WaitReleaseStream = ReceiverStream<Result<WaitReleaseEvent, tonic::Status>>;

    async fn wait_release(
        &self,
        request: tonic::Request<WaitReleaseRequest>,
    ) -> std::result::Result<tonic::Response<Self::WaitReleaseStream>, tonic::Status> {
        tracing::debug!("wait_release stream");
        let actor = authorize::extract_actor(&request)?;
        let req = request.into_inner();

        let release_intent_id: uuid::Uuid = req
            .release_intent_id
            .parse()
            .context("release_intent_id")
            .to_internal_error()?;

        let intent_org = sqlx::query_scalar!(
            "SELECT p.organisation FROM release_intents ri
             JOIN projects p ON p.id = ri.project_id
             WHERE ri.id = $1",
            release_intent_id,
        )
        .fetch_optional(&self.state.db)
        .await
        .context("resolve intent organisation")
        .to_internal_error()?
        .ok_or_else(|| tonic::Status::not_found("release intent not found"))?;

        authorize::require_org_access(
            &self.state.db,
            &actor,
            &intent_org,
            authorize::OrgRole::Member,
        )
        .await?;

        let (tx, rx) = mpsc::channel(32);
        let release_registry = self.state.release_registry();
        let logs_registry = self.state.release_logs_registry();
        let db = self.state.db.clone();

        let nats = self.state.nats.clone();

        tokio::spawn(async move {
            let nats_subject = format!("forest.release.status.{}", release_intent_id);
            let mut nats_sub = match nats.subscribe(nats_subject).await {
                Ok(sub) => sub,
                Err(e) => {
                    let _ = tx
                        .send(Err(tonic::Status::internal(format!(
                            "failed to subscribe to NATS: {e}"
                        ))))
                        .await;
                    return;
                }
            };

            let mut last_statuses: std::collections::HashMap<
                uuid::Uuid,
                forest_models::ReleaseStatus,
            > = std::collections::HashMap::new();
            let mut log_cursors: std::collections::HashMap<
                uuid::Uuid,
                std::collections::HashMap<uuid::Uuid, i64>,
            > = std::collections::HashMap::new();
            let mut writer_stages: std::collections::HashMap<uuid::Uuid, Option<String>> =
                std::collections::HashMap::new();
            let mut shown_logs: std::collections::HashMap<
                uuid::Uuid,
                terraform_output_values::OutputValues,
            > = std::collections::HashMap::new();
            let mut last_stage_statuses: std::collections::HashMap<String, String> =
                std::collections::HashMap::new();

            let mut fallback_interval = tokio::time::interval(std::time::Duration::from_secs(2));
            fallback_interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
            let mut replay_announced = false;

            loop {
                tokio::select! {
                    _msg = nats_sub.next() => {}
                    _ = fallback_interval.tick() => {}
                }

                if let Ok(Some(intent_row)) = sqlx::query!(
                    "SELECT stages, stage_states FROM release_intents WHERE id = $1",
                    release_intent_id,
                )
                .fetch_optional(&db)
                .await
                    && let (Some(stages_json), Some(stage_states_json)) =
                        (&intent_row.stages, &intent_row.stage_states)
                {
                    if let (Ok(stages), Ok(stage_states)) = (
                        serde_json::from_value::<PipelineStages>(stages_json.clone()),
                        serde_json::from_value::<StageStates>(stage_states_json.clone()),
                    ) {
                        for (stage_id, state) in &stage_states {
                            let status_str = format!("{:?}", state.status).to_uppercase();
                            let changed = last_stage_statuses
                                .get(stage_id)
                                .is_none_or(|prev| *prev != status_str);

                            if changed {
                                last_stage_statuses.insert(stage_id.clone(), status_str.clone());

                                let stage_type = stages
                                    .get(stage_id)
                                    .map(|def| match &def.config {
                                        StageConfig::Deploy { .. } => "deploy",
                                        StageConfig::Wait { .. } => "wait",
                                        StageConfig::Plan { .. } => "plan",
                                        StageConfig::Gate { .. } => "gate",
                                        StageConfig::Policy { .. } => "policy",
                                    })
                                    .unwrap_or("unknown");

                                let event = WaitReleaseEvent {
                                    event: Some(wait_release_event::Event::StageUpdate(
                                        PipelineStageUpdate {
                                            stage_id: stage_id.clone(),
                                            stage_type: stage_type.to_string(),
                                            status: status_str,
                                            queued_at: state.queued_at.clone(),
                                            started_at: state.started_at.clone(),
                                            completed_at: state.completed_at.clone(),
                                            wait_until: state.wait_until.clone(),
                                            error_message: state.error_message.clone(),
                                            approval_status: state
                                                .approval_status
                                                .map(|a| a.as_str().to_string()),
                                            depends_on: stages
                                                .get(stage_id)
                                                .map(|def| def.depends_on.clone())
                                                .unwrap_or_default(),
                                        },
                                    )),
                                };

                                if tx.send(Ok(event)).await.is_err() {
                                    return;
                                }
                            }
                        }
                    }
                }

                let done = 'pass: {
                    match release_registry
                        .get_release_status_by_intent(&release_intent_id)
                        .await
                    {
                        Ok(status_infos) => {
                            if status_infos.is_empty() {
                                break 'pass !last_stage_statuses.is_empty()
                                    && last_stage_statuses.values().all(|s| {
                                        matches!(
                                            s.as_str(),
                                            "SUCCEEDED" | "FAILED" | "CANCELLED" | "SUPERSEDED"
                                        )
                                    });
                            }

                            let mut all_finalized = true;
                            for status_info in &status_infos {
                                let status_changed = last_statuses
                                    .get(&status_info.release_id)
                                    .map(|prev| *prev != status_info.status)
                                    .unwrap_or(true);

                                if status_changed {
                                    last_statuses
                                        .insert(status_info.release_id, status_info.status);

                                    let event = WaitReleaseEvent {
                                        event: Some(wait_release_event::Event::StatusUpdate(
                                            ReleaseStatusUpdate {
                                                destination: status_info.destination.clone(),
                                                status: status_info.status.to_string(),
                                                stage_id: status_info.stage_id.clone(),
                                            },
                                        )),
                                    };

                                    if tx.send(Ok(event)).await.is_err() {
                                        return;
                                    }
                                }

                                if !status_info.status.is_finalized() {
                                    all_finalized = false;
                                }
                            }

                            let mut destinations = std::collections::HashSet::new();
                            for status_info in &status_infos {
                                if !destinations.insert(status_info.destination_id) {
                                    continue;
                                }
                                let runs: Vec<release_logs::StageRun<'_>> = status_infos
                                    .iter()
                                    .filter(|run| run.destination_id == status_info.destination_id)
                                    .map(|run| release_logs::StageRun {
                                        stage_id: run.stage_id.as_deref(),
                                        queued_at: run.queued_at,
                                    })
                                    .collect();
                                let seen =
                                    log_cursors.entry(status_info.destination_id).or_default();

                                match logs_registry
                                    .get_unseen_logs(
                                        release_intent_id,
                                        status_info.destination_id,
                                        seen,
                                    )
                                    .await
                                {
                                    Ok(log_blocks) => {
                                        for block in log_blocks {
                                            seen.insert(block.release_attempt, block.sequence);
                                            let stage_id = writer_stages
                                                .entry(block.release_attempt)
                                                .or_insert_with(|| {
                                                    release_logs::stage_of(&runs, block.created)
                                                        .map(str::to_string)
                                                })
                                                .as_deref();

                                            let shown = shown_logs
                                                .entry(block.release_attempt)
                                                .or_default();
                                            let lines =
                                                block.log_lines.iter().flat_map(|log_line| {
                                                    let lines: Vec<String> = match log_line.channel
                                                    {
                                                        LogChannel::Stdout if !log_line.native => {
                                                            shown
                                                                .line(&log_line.line)
                                                                .map(|line| line.into_owned())
                                                                .collect()
                                                        }
                                                        LogChannel::Stdout | LogChannel::Stderr => {
                                                            vec![log_line.line.clone()]
                                                        }
                                                    };
                                                    lines
                                                        .into_iter()
                                                        .map(move |line| (log_line, line))
                                                });
                                            for (log_line, line) in lines {
                                                let event = WaitReleaseEvent {
                                                    event: Some(wait_release_event::Event::LogLine(
                                                        ReleaseLogLine {
                                                            destination: status_info.destination.clone(),
                                                            line,
                                                            timestamp: log_line.timestamp.to_string(),
                                                            channel: match log_line.channel {
                                                                LogChannel::Stdout => {
                                                                    forest_grpc_interface::LogChannel::Stdout
                                                                        .into()
                                                                }
                                                                LogChannel::Stderr => {
                                                                    forest_grpc_interface::LogChannel::Stderr
                                                                        .into()
                                                                }
                                                            },
                                                            stage_id: stage_id.map(str::to_string),
                                                        },
                                                    )),
                                                };

                                                if tx.send(Ok(event)).await.is_err() {
                                                    return;
                                                }
                                            }
                                        }
                                    }
                                    Err(e) => {
                                        tracing::warn!(
                                            destination = %status_info.destination,
                                            "error polling logs: {e:#}"
                                        );
                                    }
                                }
                            }

                            if !last_stage_statuses.is_empty() {
                                let all_stages_terminal = last_stage_statuses.values().all(|s| {
                                    matches!(
                                        s.as_str(),
                                        "SUCCEEDED" | "FAILED" | "CANCELLED" | "SUPERSEDED"
                                    )
                                });
                                break 'pass all_finalized && all_stages_terminal;
                            }

                            all_finalized
                        }
                        Err(e) => {
                            tracing::warn!("error polling release status: {e:#}");
                            let _ = tx
                                .send(Err(tonic::Status::internal(format!(
                                    "error polling status: {e}"
                                ))))
                                .await;
                            return;
                        }
                    }
                };

                if !replay_announced {
                    replay_announced = true;
                    let event = WaitReleaseEvent {
                        event: Some(wait_release_event::Event::ReplayComplete(ReplayComplete {})),
                    };
                    if tx.send(Ok(event)).await.is_err() {
                        return;
                    }
                }

                if done {
                    break;
                }
            }
        });

        Ok(Response::new(ReceiverStream::new(rx)))
    }

    async fn get_releases_by_actor(
        &self,
        request: tonic::Request<GetReleasesByActorRequest>,
    ) -> std::result::Result<tonic::Response<GetReleasesByActorResponse>, tonic::Status> {
        let caller = authorize::extract_actor(&request)?;

        let req = request.into_inner();

        let actor_id: uuid::Uuid = req
            .actor_id
            .parse()
            .context("invalid actor_id")
            .to_internal_error()?;

        let valid_types = ["user", "app"];
        if !valid_types.contains(&req.actor_type.as_str()) {
            return Err(tonic::Status::invalid_argument(
                "actor_type must be 'user' or 'app'",
            ));
        }

        let caller_matches = match (&caller, req.actor_type.as_str(), actor_id) {
            (Actor::User { user_id }, "user", id) => *user_id == id,
            (Actor::App { app_id, .. }, "app", id) => *app_id == id,
            (Actor::ServiceAccount { service_account_id }, "app", id) => *service_account_id == id,
            _ => false,
        };
        if !caller_matches {
            return Err(tonic::Status::permission_denied(
                "callers may only query their own releases",
            ));
        }

        let page_size = if req.page_size > 0 {
            req.page_size as i64
        } else {
            20
        };
        let offset = req.page_token.parse::<i64>().unwrap_or(0);

        let results = self
            .state
            .release_registry()
            .get_releases_by_actor(&actor_id, &req.actor_type, page_size, offset)
            .await
            .context("get releases by actor")
            .to_internal_error()?;

        let has_more = results.len() as i64 >= page_size;
        let next_page_token = if has_more {
            (offset + page_size).to_string()
        } else {
            String::new()
        };

        Ok(Response::new(GetReleasesByActorResponse {
            releases: results
                .into_iter()
                .map(|r| ReleaseIntentSummary {
                    release_intent_id: r.release_intent_id.to_string(),
                    artifact_id: r.artifact_id.to_string(),
                    project: Some(r.project.into()),
                    destinations: r
                        .destinations
                        .into_iter()
                        .map(|d| ReleaseDestinationStatus {
                            destination: d.destination,
                            environment: d.environment,
                            status: d.status,
                        })
                        .collect(),
                    created_at: r.created_at.to_rfc3339(),
                })
                .collect(),
            next_page_token,
        }))
    }

    async fn get_organisations(
        &self,
        request: tonic::Request<GetOrganisationsRequest>,
    ) -> std::result::Result<tonic::Response<GetOrganisationsResponse>, tonic::Status> {
        tracing::debug!("get organisations");
        let _req = request.into_inner();

        let organisations = self
            .state
            .release_registry()
            .get_organisations()
            .await
            .context("failed to find organisations")
            .to_internal_error()?;

        Ok(Response::new(GetOrganisationsResponse {
            organisations: organisations.into_iter().map(|n| n.into()).collect(),
        }))
    }

    async fn get_projects(
        &self,
        request: tonic::Request<GetProjectsRequest>,
    ) -> std::result::Result<tonic::Response<GetProjectsResponse>, tonic::Status> {
        let actor = authorize::extract_actor(&request)?;
        let req = request.into_inner();
        tracing::debug!("get projects: {req:?}");

        if let Some(get_projects_request::Query::Organisation(ref org)) = req.query {
            authorize::require_org_access(
                &self.state.db,
                &actor,
                &org.organisation,
                authorize::OrgRole::Member,
            )
            .await?;
        }

        let projects = match req.query.context("query is required").to_internal_error()? {
            get_projects_request::Query::Organisation(organisation) => self
                .state
                .release_registry()
                .get_projects_by_organisation(&organisation.into())
                .await
                .context("failed to find projects")
                .to_internal_error()?,
        };

        Ok(Response::new(GetProjectsResponse {
            projects: projects.into_iter().map(|n| n.to_string()).collect(),
        }))
    }

    async fn create_project(
        &self,
        request: tonic::Request<CreateProjectRequest>,
    ) -> std::result::Result<tonic::Response<CreateProjectResponse>, tonic::Status> {
        let actor = authorize::extract_actor(&request)?;
        let req = request.into_inner();

        authorize::require_org_access(
            &self.state.db,
            &actor,
            &req.organisation,
            authorize::OrgRole::Member,
        )
        .await?;
        tracing::debug!(
            organisation = %req.organisation,
            project = %req.project,
            "create project"
        );

        self.state
            .release_registry()
            .create_project(&req.organisation, &req.project)
            .await
            .context("create project")
            .to_internal_error()?;

        self.state
            .org_rule_set_registry()
            .reconcile_project(&req.organisation, &req.project)
            .await
            .context("reconcile org rule sets for project")
            .to_internal_error()?;

        Ok(Response::new(CreateProjectResponse {
            project: Some(Project {
                organisation: req.organisation,
                project: req.project,
                readme: String::new(),
                description: String::new(),
                metadata: Some(Default::default()),
            }),
        }))
    }

    async fn get_project(
        &self,
        request: tonic::Request<GetProjectRequest>,
    ) -> std::result::Result<tonic::Response<GetProjectResponse>, tonic::Status> {
        let actor = authorize::extract_actor(&request)?;
        let req = request.into_inner();

        authorize::require_org_access(
            &self.state.db,
            &actor,
            &req.organisation,
            authorize::OrgRole::Member,
        )
        .await?;

        let rec = self
            .state
            .release_registry()
            .get_project(&req.organisation, &req.project)
            .await
            .context("get project")
            .to_internal_error()?;

        let rec = match rec {
            Some(r) => r,
            None => {
                return Err(tonic::Status::not_found(format!(
                    "project {}/{} not found",
                    req.organisation, req.project
                )));
            }
        };

        Ok(Response::new(GetProjectResponse {
            project_id: rec.id.to_string(),
            project: Some(projects_wire::to_proto(rec)),
        }))
    }

    async fn update_project(
        &self,
        request: tonic::Request<UpdateProjectRequest>,
    ) -> std::result::Result<tonic::Response<UpdateProjectResponse>, tonic::Status> {
        self.features.update_project.grpc(request).await
    }

    async fn get_destination_states(
        &self,
        request: tonic::Request<GetDestinationStatesRequest>,
    ) -> std::result::Result<tonic::Response<GetDestinationStatesResponse>, tonic::Status> {
        let actor = authorize::extract_actor(&request)?;
        let req = request.into_inner();

        authorize::require_org_access(
            &self.state.db,
            &actor,
            &req.organisation,
            authorize::OrgRole::Member,
        )
        .await?;

        let project_id = if let Some(project) = &req.project {
            let id = self
                .state
                .release_registry()
                .get_project_id(&req.organisation, project)
                .await
                .context("resolve project")
                .to_internal_error()?;
            Some(id)
        } else {
            None
        };

        let event_store = self.state.release_event_store();

        let rows = event_store
            .get_destination_states(&req.organisation, project_id.as_ref())
            .await
            .context("get destination states")
            .to_internal_error()?;

        let display = self.state.release_intent_display();
        let mut policy_blockers = PolicyBlockerCache::new();
        let mut destinations = Vec::with_capacity(rows.len());
        for r in rows {
            let error_message = if r.status == "QUEUED" {
                match release_policy_blocker(
                    &display,
                    &r.release_intent_id,
                    &r.environment,
                    &mut policy_blockers,
                )
                .await
                {
                    Some(reason) => Some(reason),
                    None => plan_wait(&display, &r.release_id).await,
                }
            } else {
                r.error_message
            };
            destinations.push(forest_grpc_interface::DestinationState {
                destination_id: r.destination_id.to_string(),
                destination_name: r.destination_name,
                environment: r.environment,
                release_id: Some(r.release_id.to_string()),
                artifact_id: Some(r.artifact_id.to_string()),
                status: Some(r.status),
                error_message,
                queued_at: Some(r.queued_at.to_rfc3339()),
                assigned_at: r.assigned_at.map(|t| t.to_rfc3339()),
                started_at: r.started_at.map(|t| t.to_rfc3339()),
                completed_at: r.completed_at.map(|t| t.to_rfc3339()),
                queue_position: r.queue_position.map(|p| p as i32),
                release_intent_id: Some(r.release_intent_id.to_string()),
                stage_id: r.stage_id,
            });
        }

        Ok(Response::new(GetDestinationStatesResponse {
            destinations,
            pipeline_runs: Vec::new(),
        }))
    }

    async fn get_release_intent_states(
        &self,
        request: tonic::Request<GetReleaseIntentStatesRequest>,
    ) -> std::result::Result<tonic::Response<GetReleaseIntentStatesResponse>, tonic::Status> {
        let actor = authorize::extract_actor(&request)?;
        let req = request.into_inner();

        authorize::require_org_access(
            &self.state.db,
            &actor,
            &req.organisation,
            authorize::OrgRole::Member,
        )
        .await?;

        let project_id = if let Some(project) = &req.project {
            let id = self
                .state
                .release_registry()
                .get_project_id(&req.organisation, project)
                .await
                .context("resolve project")
                .to_internal_error()?;
            Some(id)
        } else {
            None
        };

        let event_store = self.state.release_event_store();

        let results = event_store
            .get_release_intent_states(
                &req.organisation,
                project_id.as_ref(),
                req.include_completed,
            )
            .await
            .context("get release intent states")
            .to_internal_error()?;
        let ids: Vec<Uuid> = results.iter().map(|(i, _)| i.release_intent_id).collect();
        let mut origins: std::collections::HashMap<Uuid, IntentOrigin> = if ids.is_empty() {
            Default::default()
        } else {
            sqlx::query_as::<_, IntentOrigin>(
                "SELECT ri.id, a.slug, a.ref->>'commit_sha' AS commit_sha,
                        COALESCE(a.metadata->>'forest_pr_number', a.metadata->>'forest.pr.number')
                          AS pr_number,
                        a.metadata ? 'forest_pr_preview' AS preview
                 FROM release_intents ri
                 JOIN annotations a ON a.id = ri.annotation_id
                 WHERE ri.id = ANY($1)",
            )
            .bind(&ids)
            .fetch_all(&self.state.db)
            .await
            .context("read release origins")
            .to_internal_error()?
            .into_iter()
            .map(|origin| (origin.id, origin))
            .collect()
        };
        let results: Vec<_> = results
            .into_iter()
            .filter(|(i, _)| {
                !req.exclude_previews
                    || !origins
                        .get(&i.release_intent_id)
                        .is_some_and(|o| o.preview == Some(true))
            })
            .collect();

        let release_ids: Vec<Uuid> = results
            .iter()
            .flat_map(|(_, steps)| steps.iter().map(|step| step.release_id))
            .collect();
        let mut requeues = if release_ids.is_empty() {
            std::collections::HashMap::new()
        } else {
            event_store
                .requeues(&release_ids)
                .await
                .to_internal_error()?
        };

        let display = self.state.release_intent_display();
        let mut policy_blockers = PolicyBlockerCache::new();
        let mut release_intents = Vec::with_capacity(results.len());
        for (intent, steps) in results {
            let mut stages = intent_to_stage_states(&display, &intent, &mut policy_blockers).await;
            let mut proto_steps = Vec::with_capacity(steps.len());
            for s in steps {
                let interruptions = requeues.remove(&s.release_id).unwrap_or_default();
                let error_message = if s.status == "QUEUED" {
                    match release_policy_blocker(
                        &display,
                        &intent.release_intent_id,
                        &s.environment,
                        &mut policy_blockers,
                    )
                    .await
                    {
                        Some(reason) => Some(reason),
                        None => {
                            let wait = plan_wait(&display, &s.release_id).await;
                            if let Some(reason) = &wait {
                                show_plan_wait(&mut stages, s.stage_id.as_deref(), reason);
                            }
                            wait
                        }
                    }
                } else {
                    s.error_message
                };
                proto_steps.push(forest_grpc_interface::ReleaseStepState {
                    release_id: s.release_id.to_string(),
                    stage_id: s.stage_id,
                    destination_name: s.destination_name,
                    environment: s.environment,
                    status: s.status,
                    queued_at: Some(s.queued_at.to_rfc3339()),
                    assigned_at: s.assigned_at.map(|t| t.to_rfc3339()),
                    started_at: s.started_at.map(|t| t.to_rfc3339()),
                    completed_at: s.completed_at.map(|t| t.to_rfc3339()),
                    error_message,
                    attempt: (!interruptions.is_empty()).then(|| interruptions.len() as i32 + 1),
                    interruptions,
                });
            }

            let origin = origins.remove(&intent.release_intent_id);
            release_intents.push(forest_grpc_interface::ReleaseIntentState {
                release_intent_id: intent.release_intent_id.to_string(),
                artifact_id: intent.artifact_id.to_string(),
                project: intent.project,
                created_at: intent.created_at.to_rfc3339(),
                stages,
                steps: proto_steps,
                slug: origin.as_ref().and_then(|o| o.slug.clone()),
                commit_sha: origin.as_ref().and_then(|o| o.commit_sha.clone()),
                pr_number: origin
                    .as_ref()
                    .and_then(|o| o.pr_number.as_deref()?.parse().ok()),
                preview: origin.is_some_and(|o| o.preview == Some(true)),
            });
        }

        Ok(Response::new(GetReleaseIntentStatesResponse {
            release_intents,
        }))
    }

    async fn approve_plan_stage(
        &self,
        request: tonic::Request<ApprovePlanStageRequest>,
    ) -> Result<Response<ApprovePlanStageResponse>, tonic::Status> {
        let actor = authorize::extract_actor(&request)?;
        let req = request.into_inner();
        let intent_id: Uuid = req
            .release_intent_id
            .parse()
            .context("invalid release_intent_id")
            .to_internal_error()?;

        let intent_org = sqlx::query_scalar!(
            "SELECT p.organisation FROM release_intents ri
             JOIN projects p ON p.id = ri.project_id
             WHERE ri.id = $1",
            intent_id,
        )
        .fetch_optional(&self.state.db)
        .await
        .context("resolve intent organisation")
        .to_internal_error()?
        .ok_or_else(|| tonic::Status::not_found("release intent not found"))?;

        authorize::require_org_access(
            &self.state.db,
            &actor,
            &intent_org,
            authorize::OrgRole::Member,
        )
        .await?;

        let by = crate::services::approvals::Decider {
            username: crate::grpc::secrets::actor_label(&self.state.db, &actor).await,
            user_id: match actor {
                crate::actor::Actor::User { user_id } => Some(user_id),
                _ => None,
            },
        };
        let mut scope = self
            .state
            .event_store
            .begin_transaction()
            .await
            .context("begin tx")
            .to_internal_error()?;
        let tx = scope.tx();

        let intent = sqlx::query!(
            "SELECT stages, stage_states, status FROM release_intents WHERE id = $1 FOR UPDATE",
            intent_id,
        )
        .fetch_optional(&mut **tx)
        .await
        .context("fetch intent")
        .to_internal_error()?
        .context("release intent not found")
        .to_internal_error()?;

        if intent.status != "ACTIVE" {
            return Err(tonic::Status::failed_precondition("intent is not active"));
        }

        let stages: PipelineStages = intent
            .stages
            .context("intent has no pipeline stages")
            .to_internal_error()
            .and_then(|v| {
                serde_json::from_value(v)
                    .context("parse stages")
                    .to_internal_error()
            })?;

        let stage_def = stages.get(&req.stage_id).ok_or_else(|| {
            tonic::Status::not_found(format!("stage '{}' not found", req.stage_id))
        })?;

        if !matches!(stage_def.config, StageConfig::Plan { .. }) {
            return Err(tonic::Status::failed_precondition(
                "stage is not a plan stage",
            ));
        }

        let mut stage_states: StageStates = intent
            .stage_states
            .map(serde_json::from_value)
            .transpose()
            .context("parse stage_states")
            .to_internal_error()?
            .unwrap_or_default();

        let state = stage_states
            .get_mut(&req.stage_id)
            .ok_or_else(|| tonic::Status::not_found("stage state not found"))?;

        if state.approval_status != Some(ApprovalStatus::AwaitingApproval) {
            return Err(tonic::Status::failed_precondition(
                "stage is not awaiting approval",
            ));
        }
        if state.stale_by.is_some() {
            return Err(tonic::Status::failed_precondition(
                state.error_message.clone().unwrap_or_else(|| {
                    "this plan is stale; reject it and release again to plan afresh".into()
                }),
            ));
        }

        if forest_persistence::repositories::pr_preview::proposed(tx, intent_id)
            .await
            .map_err(|_| tonic::Status::internal("could not check release proposal"))?
        {
            return Err(tonic::Status::failed_precondition(
                "proposed releases cannot be approved",
            ));
        }

        state.approval_status = Some(ApprovalStatus::Approved);
        state.approval_at = Some(chrono::Utc::now().to_rfc3339());
        state.approved_by = Some(by.username.clone());

        let stage_states_json = serde_json::to_value(&stage_states)
            .context("serialize stage_states")
            .to_internal_error()?;

        sqlx::query!(
            "UPDATE release_intents SET stage_states = $2 WHERE id = $1",
            intent_id,
            stage_states_json,
        )
        .execute(&mut **tx)
        .await
        .context("update intent")
        .to_internal_error()?;

        crate::services::approvals::sync_plan_approvals(
            &mut scope,
            intent_id,
            &stages,
            &stage_states,
            true,
            Some(&by),
        )
        .await
        .context("record the approval")
        .to_internal_error()?;
        crate::persistence::repositories::release_intent_display_capture::capture(
            &mut scope,
            &[intent_id],
        )
        .await
        .to_internal_error()?;
        let committed = scope.commit().await.context("commit").to_internal_error()?;
        let projection_receipt = committed
            .events
            .iter()
            .rev()
            .find_map(|event| self.projection_receipt(intent_id, event));

        let _ = self
            .state
            .nats
            .publish("forest.intent.evaluate", intent_id.to_string().into())
            .await;

        Ok(Response::new(ApprovePlanStageResponse {
            projection_receipt,
        }))
    }

    async fn reject_plan_stage(
        &self,
        request: tonic::Request<RejectPlanStageRequest>,
    ) -> Result<Response<RejectPlanStageResponse>, tonic::Status> {
        let actor = authorize::extract_actor(&request)?;
        let req = request.into_inner();
        let intent_id: Uuid = req
            .release_intent_id
            .parse()
            .context("invalid release_intent_id")
            .to_internal_error()?;

        let intent_org = sqlx::query_scalar!(
            "SELECT p.organisation FROM release_intents ri
             JOIN projects p ON p.id = ri.project_id
             WHERE ri.id = $1",
            intent_id,
        )
        .fetch_optional(&self.state.db)
        .await
        .context("resolve intent organisation")
        .to_internal_error()?
        .ok_or_else(|| tonic::Status::not_found("release intent not found"))?;

        authorize::require_org_access(
            &self.state.db,
            &actor,
            &intent_org,
            authorize::OrgRole::Member,
        )
        .await?;

        let by = crate::services::approvals::Decider {
            username: crate::grpc::secrets::actor_label(&self.state.db, &actor).await,
            user_id: match actor {
                crate::actor::Actor::User { user_id } => Some(user_id),
                _ => None,
            },
        };
        let mut scope = self
            .state
            .event_store
            .begin_transaction()
            .await
            .context("begin tx")
            .to_internal_error()?;
        let tx = scope.tx();

        let intent = sqlx::query!(
            "SELECT stages, stage_states, status FROM release_intents WHERE id = $1 FOR UPDATE",
            intent_id,
        )
        .fetch_optional(&mut **tx)
        .await
        .context("fetch intent")
        .to_internal_error()?
        .context("release intent not found")
        .to_internal_error()?;

        if intent.status != "ACTIVE" {
            return Err(tonic::Status::failed_precondition("intent is not active"));
        }

        let stages: PipelineStages = intent
            .stages
            .context("intent has no pipeline stages")
            .to_internal_error()
            .and_then(|v| {
                serde_json::from_value(v)
                    .context("parse stages")
                    .to_internal_error()
            })?;

        let stage_def = stages.get(&req.stage_id).ok_or_else(|| {
            tonic::Status::not_found(format!("stage '{}' not found", req.stage_id))
        })?;

        if !matches!(stage_def.config, StageConfig::Plan { .. }) {
            return Err(tonic::Status::failed_precondition(
                "stage is not a plan stage",
            ));
        }

        let mut stage_states: StageStates = intent
            .stage_states
            .map(serde_json::from_value)
            .transpose()
            .context("parse stage_states")
            .to_internal_error()?
            .unwrap_or_default();

        let state = stage_states
            .get_mut(&req.stage_id)
            .ok_or_else(|| tonic::Status::not_found("stage state not found"))?;

        if state.approval_status != Some(ApprovalStatus::AwaitingApproval) {
            return Err(tonic::Status::failed_precondition(
                "stage is not awaiting approval",
            ));
        }

        state.approval_status = Some(ApprovalStatus::Rejected);
        state.approval_at = Some(chrono::Utc::now().to_rfc3339());

        let stage_states_json = serde_json::to_value(&stage_states)
            .context("serialize stage_states")
            .to_internal_error()?;

        sqlx::query!(
            "UPDATE release_intents SET stage_states = $2 WHERE id = $1",
            intent_id,
            stage_states_json,
        )
        .execute(&mut **tx)
        .await
        .context("update intent")
        .to_internal_error()?;

        crate::services::approvals::sync_plan_approvals(
            &mut scope,
            intent_id,
            &stages,
            &stage_states,
            true,
            Some(&by),
        )
        .await
        .context("record the approval")
        .to_internal_error()?;
        crate::persistence::repositories::release_intent_display_capture::capture(
            &mut scope,
            &[intent_id],
        )
        .await
        .to_internal_error()?;
        let committed = scope.commit().await.context("commit").to_internal_error()?;
        let projection_receipt = committed
            .events
            .iter()
            .rev()
            .find_map(|event| self.projection_receipt(intent_id, event));

        let _ = self
            .state
            .nats
            .publish("forest.intent.evaluate", intent_id.to_string().into())
            .await;

        Ok(Response::new(RejectPlanStageResponse {
            projection_receipt,
        }))
    }

    async fn cancel_release(
        &self,
        request: tonic::Request<CancelReleaseRequest>,
    ) -> Result<Response<CancelReleaseResponse>, tonic::Status> {
        use crate::services::release_jobs::ReleaseJobsState as _;

        let actor = authorize::extract_actor(&request)?;
        let req = request.into_inner();
        let intent_id: Uuid = req
            .release_intent_id
            .parse()
            .map_err(|_| tonic::Status::invalid_argument("invalid release_intent_id"))?;

        let intent_org = sqlx::query_scalar!(
            "SELECT p.organisation FROM release_intents ri
             JOIN projects p ON p.id = ri.project_id
             WHERE ri.id = $1",
            intent_id,
        )
        .fetch_optional(&self.state.db)
        .await
        .context("resolve intent organisation")
        .to_internal_error()?
        .ok_or_else(|| tonic::Status::not_found("release intent not found"))?;

        authorize::require_org_access(
            &self.state.db,
            &actor,
            &intent_org,
            authorize::OrgRole::Member,
        )
        .await?;

        let mut conn = self
            .state
            .db
            .acquire()
            .await
            .context("acquire a connection")
            .to_internal_error()?;
        let preview = forest_persistence::repositories::pr_preview::proposed(&mut conn, intent_id)
            .await
            .map_err(|_| tonic::Status::internal("could not check release proposal"))?;
        drop(conn);

        let open: Vec<(Uuid, String, String)> = sqlx::query_as(
            "SELECT rs.release_id, d.name, rs.status
             FROM release_states rs JOIN destinations d ON d.id = rs.destination_id
             WHERE rs.release_intent_id = $1
               AND rs.status IN ('QUEUED', 'ASSIGNED', 'RUNNING')
             ORDER BY d.name",
        )
        .bind(intent_id)
        .fetch_all(&self.state.db)
        .await
        .context("load the release's open work")
        .to_internal_error()?;

        let by = crate::grpc::secrets::actor_label(&self.state.db, &actor).await;
        let reason = match req.reason.as_deref().map(str::trim) {
            Some(reason) if !reason.is_empty() => format!("cancelled by {by}: {reason}"),
            _ => format!("cancelled by {by}"),
        };
        let jobs = self.state.release_jobs();
        let mut cancelled = Vec::new();
        let mut running = Vec::new();
        for (release_id, destination, _status) in open {
            if jobs
                .cancel(release_id, &reason, preview)
                .await
                .context("cancel the release")
                .to_internal_error()?
            {
                crate::release_reaper::mark_preview_failed(
                    &self.state.release_event_store(),
                    &self.state.release_registry(),
                    &self.state.destination_registry(),
                    &self.state.event_bus(),
                    release_id,
                    "unavailable",
                )
                .await;
                cancelled.push(destination);
            } else if !preview {
                running.push(destination);
            }
        }

        let _ = self
            .state
            .nats
            .publish("forest.intent.evaluate", intent_id.to_string().into())
            .await;

        Ok(Response::new(CancelReleaseResponse { cancelled, running }))
    }

    async fn check_drift(
        &self,
        request: tonic::Request<CheckDriftRequest>,
    ) -> Result<Response<CheckDriftResponse>, tonic::Status> {
        let actor = authorize::extract_actor(&request)?;
        let req = request.into_inner();
        let project = req
            .project
            .clone()
            .ok_or_else(|| tonic::Status::invalid_argument("project is required"))?;

        authorize::require_project_access(
            &self.state.db,
            &actor,
            &project,
            authorize::OrgRole::Admin,
        )
        .await?;

        let resp = super::release_drift::check_drift(&self.state, req)
            .await
            .map_err(|e| tonic::Status::failed_precondition(format!("{e:#}")))?;
        Ok(Response::new(resp))
    }

    async fn get_plan_output(
        &self,
        request: tonic::Request<GetPlanOutputRequest>,
    ) -> Result<Response<GetPlanOutputResponse>, tonic::Status> {
        let actor = authorize::extract_actor(&request)?;
        let req = request.into_inner();
        let intent_id: Uuid = req
            .release_intent_id
            .parse()
            .context("invalid release_intent_id")
            .to_internal_error()?;

        let intent_org = sqlx::query_scalar!(
            "SELECT p.organisation FROM release_intents ri
             JOIN projects p ON p.id = ri.project_id
             WHERE ri.id = $1",
            intent_id,
        )
        .fetch_optional(&self.state.db)
        .await
        .context("resolve intent organisation")
        .to_internal_error()?
        .ok_or_else(|| tonic::Status::not_found("release intent not found"))?;

        authorize::require_org_access(
            &self.state.db,
            &actor,
            &intent_org,
            authorize::OrgRole::Member,
        )
        .await?;

        let intent = sqlx::query!(
            "SELECT stages, stage_states FROM release_intents WHERE id = $1",
            intent_id,
        )
        .fetch_optional(&self.state.db)
        .await
        .context("fetch intent")
        .to_internal_error()?
        .context("release intent not found")
        .to_internal_error()?;

        let stages: PipelineStages = intent
            .stages
            .context("intent has no pipeline stages")
            .to_internal_error()
            .and_then(|v| {
                serde_json::from_value(v)
                    .context("parse stages")
                    .to_internal_error()
            })?;

        let stage_def = stages.get(&req.stage_id).ok_or_else(|| {
            tonic::Status::not_found(format!("stage '{}' not found", req.stage_id))
        })?;

        if !matches!(
            stage_def.config,
            StageConfig::Plan { .. } | StageConfig::Policy { .. }
        ) {
            return Err(tonic::Status::failed_precondition(
                "stage is not a plan or policy stage",
            ));
        }

        let stage_states: StageStates = intent
            .stage_states
            .map(serde_json::from_value)
            .transpose()
            .context("parse stage_states")
            .to_internal_error()?
            .unwrap_or_default();

        let stage_state = stage_states.get(&req.stage_id);

        let plan_rows: Vec<PlanOutputRow> = sqlx::query_as(
            r#"SELECT rs.destination_id, rs.plan_output, rs.status,
                      d.name as destination_name
               FROM release_states rs
               JOIN destinations d ON d.id = rs.destination_id
               WHERE rs.release_intent_id = $1
                 AND rs.stage_id = $2
                 AND rs.mode = 'plan'"#,
        )
        .bind(intent_id)
        .bind(&req.stage_id)
        .fetch_all(&self.state.db)
        .await
        .context("fetch plan outputs")
        .to_internal_error()?;

        let outputs: Vec<PlanDestinationOutput> = plan_rows
            .iter()
            .map(|r| PlanDestinationOutput {
                destination_id: r.destination_id.to_string(),
                destination_name: r.destination_name.clone(),
                plan_output: {
                    let output = r.plan_output.as_deref().unwrap_or_default();
                    match output.strip_prefix(crate::destinations::terraformv1::NATIVE_PLAN_PREFIX)
                    {
                        Some(native) => native.to_owned(),
                        None => terraform_output_values::hide(output),
                    }
                },
                status: r.status.clone(),
            })
            .collect();

        let plan_output = outputs
            .iter()
            .find(|o| !o.plan_output.is_empty())
            .map(|o| o.plan_output.clone())
            .unwrap_or_default();

        let status = if let Some(s) = stage_state {
            if let Some(approval) = s.approval_status {
                format!("{:?}", approval).to_uppercase()
            } else {
                format!("{:?}", s.status).to_uppercase()
            }
        } else {
            "PENDING".to_string()
        };

        let policy_decision = if matches!(
            &stage_def.config,
            StageConfig::Plan { approval_policies, .. } if !approval_policies.is_empty()
        ) || matches!(stage_def.config, StageConfig::Policy { .. })
        {
            use crate::services::policy_decisions::PolicyDecisionsState;
            match self
                .state
                .policy_decisions()
                .decision(intent_id, &req.stage_id)
                .await
            {
                Ok(decision) => policy_decision_to_proto(decision),
                Err(e) => {
                    tracing::warn!(
                        %intent_id,
                        stage_id = req.stage_id,
                        kind = "policy_decision_unreadable",
                        "plan output without its approval policy decision: {e:#}"
                    );
                    None
                }
            }
        } else {
            None
        };

        Ok(Response::new(GetPlanOutputResponse {
            plan_output,
            status,
            outputs,
            policy_decision,
        }))
    }
}

fn policy_decision_to_proto(
    decision: crate::domains::policy_decision::PolicyDecision,
) -> Option<ApprovalPolicyDecision> {
    let decided = decision.decided?;
    Some(ApprovalPolicyDecision {
        outcome: decided.outcome.as_str().into(),
        route: decided.route,
        reason: decided.reason,
        mode: decided.mode.as_str().into(),
        enforced: decided.enforced,
        decided_at: decided.at.to_rfc3339(),
        stage_route: decided.stage_route,
        evaluations: decision
            .evaluations
            .into_iter()
            .map(|e| ApprovalPolicyEvaluation {
                release_id: e.release_id.map(|id| id.to_string()).unwrap_or_default(),
                destination_name: e.destination,
                policy: e.policy,
                version: e.version,
                hash: e.hash,
                input_digest: e.input_digest,
                outcome: e.outcome.as_str().into(),
                route: e.route,
                reason: e.reason,
                error: e.error,
                duration_ms: e.duration_ms,
                log: e.log,
            })
            .collect(),
    })
}

fn pipeline_run_to_proto(
    row: crate::services::release_event_store::PipelineRunRow,
) -> anyhow::Result<forest_grpc_interface::PipelineRunState> {
    let stages: PipelineStages = row
        .stages
        .map(serde_json::from_value)
        .transpose()
        .context("parse pipeline stages")?
        .unwrap_or_default();

    let stage_states: StageStates = row
        .stage_states
        .map(serde_json::from_value)
        .transpose()
        .context("parse stage states")?
        .unwrap_or_default();

    let proto_stages = stages
        .iter()
        .map(|(id, def)| {
            let (stage_type, environment, duration_seconds, auto_approve) =
                stage_def_to_type_fields(&def.config);
            let state = stage_states.get(id);

            let (
                status,
                queued_at,
                started_at,
                completed_at,
                error_message,
                wait_until,
                release_ids,
                approval_status,
            ) = if let Some(s) = state {
                (
                    stage_status_to_proto(&s.status) as i32,
                    s.queued_at.clone(),
                    s.started_at.clone(),
                    s.completed_at.clone(),
                    s.error_message.clone(),
                    s.wait_until.clone(),
                    s.release_ids.clone().unwrap_or_default(),
                    s.approval_status.map(|a| a.as_str().to_string()),
                )
            } else {
                (
                    forest_grpc_interface::PipelineRunStageStatus::Pending as i32,
                    None,
                    None,
                    None,
                    None,
                    None,
                    Vec::new(),
                    None,
                )
            };

            forest_grpc_interface::PipelineRunStage {
                stage_id: id.clone(),
                depends_on: def.depends_on.clone(),
                stage_type,
                status,
                environment,
                duration_seconds,
                queued_at,
                started_at,
                completed_at,
                error_message,
                wait_until,
                release_ids,
                approval_status,
                gate_deadline: state.and_then(|s| s.gate_deadline.clone()),
                gate_waiting_on: state
                    .and_then(|s| s.gate_waiting_on.clone())
                    .unwrap_or_default(),
                auto_approve,
            }
        })
        .collect();

    Ok(forest_grpc_interface::PipelineRunState {
        release_intent_id: row.release_intent_id.to_string(),
        artifact_id: row.artifact_id.to_string(),
        created_at: row.created_at.to_rfc3339(),
        stages: proto_stages,
    })
}

impl ReleaseServer {
    /// Every path that creates a release intent announces it, so delivery
    /// services see the release start whether a person or a trigger began it.
    async fn notify_release_started(
        &self,
        artifact_id: &uuid::Uuid,
        created: &crate::services::release_registry::CreatedReleaseIntent,
    ) {
        let dest_count = created.releases.len();
        let dest_names: Vec<String> = created
            .releases
            .iter()
            .map(|r| r.destination.clone())
            .collect();

        let ann_ctx = self
            .state
            .release_registry()
            .get_annotation_context(artifact_id)
            .await
            .ok();

        if let Err(e) = self
            .state
            .notification_registry()
            .create_notification(
                "RELEASE_STARTED",
                &format!(
                    "Release started: {}/{}",
                    &created.organisation, &created.project
                ),
                &format!("Release staged to {} destination(s)", dest_count),
                &created.organisation,
                &created.project,
                &NotifReleaseContext {
                    slug: ann_ctx.as_ref().map(|a| a.slug.clone()),
                    artifact_id: Some(artifact_id.to_string()),
                    release_intent_id: Some(created.release_intent_id.to_string()),
                    destination: if dest_names.len() == 1 {
                        Some(dest_names[0].clone())
                    } else {
                        None
                    },
                    destination_count: dest_count as i32,
                    source_username: ann_ctx.as_ref().and_then(|a| a.source.username.clone()),
                    source_email: ann_ctx.as_ref().and_then(|a| a.source.email.clone()),
                    source_user_id: ann_ctx.as_ref().and_then(|a| a.personal_recipient()),
                    source_attribution: ann_ctx
                        .as_ref()
                        .and_then(|a| a.personal_recipient_attribution()),
                    source_type: ann_ctx.as_ref().and_then(|a| a.source.source_type.clone()),
                    run_url: ann_ctx.as_ref().and_then(|a| a.source.run_url.clone()),
                    commit_sha: ann_ctx.as_ref().map(|a| a.reference.commit_sha.clone()),
                    commit_branch: ann_ctx
                        .as_ref()
                        .and_then(|a| a.reference.commit_branch.clone()),
                    commit_message: ann_ctx
                        .as_ref()
                        .and_then(|a| a.reference.commit_message.clone()),
                    version: ann_ctx.as_ref().and_then(|a| a.reference.version.clone()),
                    repo_url: ann_ctx.as_ref().and_then(|a| a.reference.repo_url.clone()),
                    context_title: ann_ctx.as_ref().map(|a| a.context.title.clone()),
                    context_description: ann_ctx
                        .as_ref()
                        .and_then(|a| a.context.description.clone()),
                    context_web: ann_ctx.as_ref().and_then(|a| a.context.web.clone()),
                    context_pr: ann_ctx.as_ref().and_then(|a| a.context.pr.clone()),
                    ..Default::default()
                },
            )
            .await
        {
            tracing::warn!("failed to create release started notification: {e:#}");
        }
    }
}

impl From<grpc::ArtifactContext> for crate::services::release_registry::ArtifactContext {
    fn from(value: grpc::ArtifactContext) -> Self {
        Self {
            title: value.title,
            description: value.description,
            web: value.web,
            pr: value.pr,
        }
    }
}

impl From<grpc::Source> for crate::services::release_registry::Source {
    fn from(value: grpc::Source) -> Self {
        Self {
            username: value.user,
            email: value.email,
            user_id: None,
            source_type: value.source_type,
            run_url: value.run_url,
        }
    }
}

impl From<grpc::Ref> for crate::services::release_registry::Reference {
    fn from(value: grpc::Ref) -> Self {
        Self {
            commit_sha: value.commit_sha,
            commit_branch: value.branch,
            commit_message: value.commit_message,
            version: value.version,
            repo_url: value.repo_url,
        }
    }
}

impl From<crate::services::release_registry::Reference> for grpc::Ref {
    fn from(value: crate::services::release_registry::Reference) -> Self {
        Self {
            commit_sha: value.commit_sha,
            branch: value.commit_branch,
            commit_message: value.commit_message,
            version: value.version,
            repo_url: value.repo_url,
        }
    }
}

impl From<ReleaseAnnotation> for Artifact {
    fn from(value: ReleaseAnnotation) -> Self {
        Self {
            id: value.id.into(),
            artifact_id: value.artifact_id.into(),
            metadata: value.metadata,
            source: Some(value.source.into()),
            context: Some(value.context.into()),
            r#ref: Some(value.reference.into()),
            slug: value.slug,
            project: Some(value.project.into()),
            destinations: value.destinations.into_iter().map(|d| d.into()).collect(),
            created_at: value.created_at.to_rfc3339(),
        }
    }
}

impl From<ReleaseDestination> for ArtifactDestination {
    fn from(value: ReleaseDestination) -> Self {
        Self {
            name: value.name,
            environment: value.environment,
            type_organisation: value.type_organisation,
            type_name: value.type_name,
            type_version: value.type_version as u64,
            status: value.status,
        }
    }
}

impl From<release_registry::Source> for grpc::Source {
    fn from(value: release_registry::Source) -> Self {
        Self {
            user: value.username,
            email: value.email,
            user_id: value.user_id,
            source_type: value.source_type,
            run_url: value.run_url,
        }
    }
}

async fn run_validation_with_heartbeat<F>(
    validation: F,
    event_store: &crate::services::release_event_store::ReleaseEventStore,
    release_id: Uuid,
    every: std::time::Duration,
) -> F::Output
where
    F: Future,
{
    tokio::pin!(validation);
    let mut heartbeat = tokio::time::interval(every);
    heartbeat.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    loop {
        tokio::select! {
            result = &mut validation => return result,
            _ = heartbeat.tick() => {
                let _ = event_store.heartbeat_validation(&release_id).await;
            }
        }
    }
}

impl From<release_registry::ArtifactContext> for grpc::ArtifactContext {
    fn from(value: release_registry::ArtifactContext) -> Self {
        Self {
            title: value.title,
            description: value.description,
            web: value.web,
            pr: value.pr,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use sqlx::PgPool;
    use std::time::Duration;

    #[sqlx::test(migrations = "./migrations")]
    async fn aborting_a_validation_stops_heartbeats_and_allows_reaping(pool: PgPool) {
        let events = mire::EventStore::new(pool.clone());
        events.migrate().await.unwrap();
        sqlx::query("INSERT INTO organisations (id, name) VALUES ($1, 'validation-heartbeat')")
            .bind(Uuid::new_v4())
            .execute(&pool)
            .await
            .unwrap();
        let project_id: Uuid = sqlx::query_scalar(
            "INSERT INTO projects (organisation, project) VALUES ('validation-heartbeat', 'p') RETURNING id",
        )
        .fetch_one(&pool)
        .await
        .unwrap();
        let artifact_id = Uuid::new_v4();
        let annotation_id: Uuid = sqlx::query_scalar(
            "INSERT INTO annotations (slug, artifact_id, metadata, source, context, project_id, ref)
             VALUES ('validation-heartbeat', $1, '{}', '{}', '{}', $2, '{}') RETURNING id",
        )
        .bind(artifact_id)
        .bind(project_id)
        .fetch_one(&pool)
        .await
        .unwrap();
        let destination_id: Uuid = sqlx::query_scalar(
            "WITH env AS (
                 INSERT INTO environments (organisation, name) VALUES ('validation-heartbeat', 'prod') RETURNING id
             )
             INSERT INTO destinations (name, environment, organisation, type_organisation,
                 type_name, type_version, metadata, environment_id)
             SELECT 'p', 'prod', 'validation-heartbeat', 'forest', 'terraform', 1, '{}', id FROM env RETURNING id",
        )
        .fetch_one(&pool)
        .await
        .unwrap();
        let intent_id: Uuid = sqlx::query_scalar(
            "INSERT INTO release_intents (artifact, annotation_id, project_id) VALUES ($1, $2, $3) RETURNING id",
        )
        .bind(artifact_id)
        .bind(annotation_id)
        .bind(project_id)
        .fetch_one(&pool)
        .await
        .unwrap();
        let release_id: Uuid = sqlx::query_scalar(
            "INSERT INTO release_states
                 (release_intent_id, project_id, destination_id, artifact_id, status, mode, runner_id, last_heartbeat_at)
             VALUES ($1, $2, $3, $4, 'VALIDATING', 'validate', 'validation',
                     now() - interval '10 minutes')
             RETURNING release_id",
        )
        .bind(intent_id)
        .bind(project_id)
        .bind(destination_id)
        .bind(artifact_id)
        .fetch_one(&pool)
        .await
        .unwrap();
        let nats_url = std::env::var("NATS_URL").unwrap_or_else(|_| "nats://127.0.0.1:4222".into());
        let nats = async_nats::connect(nats_url).await.unwrap();
        let store = crate::services::release_event_store::ReleaseEventStore {
            db: pool.clone(),
            nats,
            events,
        };

        let task_store = store.clone();
        let task = tokio::spawn(async move {
            run_validation_with_heartbeat(
                std::future::pending::<()>(),
                &task_store,
                release_id,
                Duration::from_millis(10),
            )
            .await
        });
        let mut refreshed = false;
        for _ in 0..100 {
            tokio::time::sleep(Duration::from_millis(5)).await;
            refreshed = sqlx::query_scalar(
                "SELECT last_heartbeat_at > now() - interval '1 minute'
                 FROM release_states WHERE release_id = $1",
            )
            .bind(release_id)
            .fetch_one(&pool)
            .await
            .unwrap();
            if refreshed {
                break;
            }
        }
        assert!(refreshed, "heartbeat should refresh the validation row");
        task.abort();
        let _ = task.await;

        sqlx::query(
            "UPDATE release_states SET last_heartbeat_at = now() - interval '10 minutes'
             WHERE release_id = $1",
        )
        .bind(release_id)
        .execute(&pool)
        .await
        .unwrap();
        tokio::time::sleep(Duration::from_millis(50)).await;
        let stuck = store.find_stuck_validations(60).await.unwrap();
        assert!(
            stuck.iter().any(|row| row.release_id == release_id),
            "cancelled validation must stop heartbeating so it can be reaped"
        );
        assert!(
            store
                .timeout_validation_if_stale(release_id, 60)
                .await
                .unwrap()
        );
        let status: String =
            sqlx::query_scalar("SELECT status FROM release_states WHERE release_id = $1")
                .bind(release_id)
                .fetch_one(&pool)
                .await
                .unwrap();
        assert_eq!(status, "TIMED_OUT");

        let intents = store
            .get_release_intent_states("validation-heartbeat", Some(&project_id), true)
            .await
            .unwrap();
        assert!(
            !intents
                .iter()
                .any(|(intent, _)| intent.release_intent_id == intent_id),
            "validation-only intents must not enter the release timeline"
        );
        sqlx::query(
            "UPDATE release_states
             SET status = 'SUCCEEDED', completed_at = now() + interval '1 minute'
             WHERE release_id = $1",
        )
        .bind(release_id)
        .execute(&pool)
        .await
        .unwrap();
        let deploy_release: Uuid = sqlx::query_scalar(
            "INSERT INTO release_states
                 (release_intent_id, project_id, destination_id, artifact_id, status, mode, completed_at)
             VALUES ($1, $2, $3, $4, 'SUCCEEDED', 'deploy', now())
             RETURNING release_id",
        )
        .bind(intent_id)
        .bind(project_id)
        .bind(destination_id)
        .bind(artifact_id)
        .fetch_one(&pool)
        .await
        .unwrap();
        let states = store
            .get_destination_states("validation-heartbeat", None)
            .await
            .unwrap();
        assert!(states.iter().any(|row| row.release_id == deploy_release));
        assert!(
            !states.iter().any(|row| row.release_id == release_id),
            "validation must not replace the current deployment"
        );
    }
}

impl From<release_registry::Project> for grpc::Project {
    fn from(value: release_registry::Project) -> Self {
        Self {
            organisation: value.organisation,
            project: value.project,
            readme: String::new(),
            description: String::new(),
            metadata: Some(Default::default()),
        }
    }
}

#[derive(sqlx::FromRow)]
struct IntentOrigin {
    id: Uuid,
    slug: Option<String>,
    commit_sha: Option<String>,
    pr_number: Option<String>,
    preview: Option<bool>,
}
