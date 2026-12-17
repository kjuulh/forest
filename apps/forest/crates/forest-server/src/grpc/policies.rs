use anyhow::Context;
use forest_domain::policies::config::PolicyType;
use forest_grpc_interface::{policy_service_server::PolicyService, *};
use tonic::Response;

use forest_grpc_mapping::error::GrpcErrorExt;

use crate::{
    actor::Actor,
    grpc::authorize,
    services::{
        policy::{self as policy_svc, PolicyRegistry},
        release_registry::ReleaseRegistry,
        users::UserService,
    },
    state::PolicyFeatures,
};

pub(crate) struct PoliciesServer {
    pub features: PolicyFeatures,
    pub db: sqlx::PgPool,
    pub nats: async_nats::Client,
    pub policies: PolicyRegistry,
    pub releases: ReleaseRegistry,
    pub users: UserService,
}

fn eval_to_grpc(e: policy_svc::PolicyEvaluation) -> PolicyEvaluation {
    let policy_type = match e.policy_type {
        PolicyType::SoakTime => 1,
        PolicyType::BranchRestriction => 2,
        PolicyType::Approval => 3,
        PolicyType::SupersedePending => 4,
    };
    let external_approval_state = e.approval_state.map(|s| ExternalApprovalState {
        required_approvals: s.required_approvals,
        current_approvals: s.current_approvals,
        decisions: s
            .decisions
            .into_iter()
            .map(|d| ExternalApprovalDecisionEntry {
                user_id: d.user_id,
                username: d.username,
                decision: d.decision,
                decided_at: d.decided_at,
                comment: d.comment,
            })
            .collect(),
    });
    PolicyEvaluation {
        policy_name: e.policy_name,
        policy_type,
        passed: e.passed,
        reason: e.reason,
        external_approval_state,
    }
}

#[async_trait::async_trait]
impl PolicyService for PoliciesServer {
    async fn create_policy(
        &self,
        request: tonic::Request<CreatePolicyRequest>,
    ) -> Result<Response<CreatePolicyResponse>, tonic::Status> {
        self.features.create.grpc(request).await
    }

    async fn update_policy(
        &self,
        request: tonic::Request<UpdatePolicyRequest>,
    ) -> Result<Response<UpdatePolicyResponse>, tonic::Status> {
        self.features.update.grpc(request).await
    }

    async fn delete_policy(
        &self,
        request: tonic::Request<DeletePolicyRequest>,
    ) -> Result<Response<DeletePolicyResponse>, tonic::Status> {
        self.features.delete.grpc(request).await
    }

    async fn list_policies(
        &self,
        request: tonic::Request<ListPoliciesRequest>,
    ) -> Result<Response<ListPoliciesResponse>, tonic::Status> {
        self.features.list.grpc(request).await
    }

    async fn evaluate_policies(
        &self,
        request: tonic::Request<EvaluatePoliciesRequest>,
    ) -> Result<Response<EvaluatePoliciesResponse>, tonic::Status> {
        let actor = authorize::extract_actor(&request)?;
        let req = request.into_inner();

        let project = req
            .project
            .context("project is required")
            .to_internal_error()?;

        let _authz = authorize::require_project_access(
            &self.db,
            &actor,
            &project,
            authorize::OrgRole::Member,
        )
        .await?;

        let project_id = self
            .releases
            .get_project_id(&project.organisation, &project.project)
            .await
            .context("resolve project")
            .to_internal_error()?;

        let release_intent_id = req
            .release_intent_id
            .as_deref()
            .map(|s| s.parse::<uuid::Uuid>())
            .transpose()
            .context("invalid release_intent_id")
            .to_internal_error()?;

        let (branch, artifact_id) = if let Some(release_intent_id) = release_intent_id {
            authorize::require_intent_in_project(
                &self.db,
                release_intent_id,
                &project.organisation,
                &project.project,
            )
            .await?;
            // Evaluate the intent's own inputs, as dispatch does, rather than a
            // hypothetical branch or another artifact's deployment history.
            let (branch, artifact_id) =
                forest_persistence::repositories::release_intents::policy_inputs(
                    &self.db,
                    project_id,
                    release_intent_id,
                )
                .await
                .map_err(|error| {
                    tracing::error!(%error, "load intent inputs for policy evaluation");
                    tonic::Status::internal("could not load release policy inputs")
                })?;
            (branch, Some(artifact_id))
        } else {
            (req.branch, None)
        };

        let evaluations = self
            .policies
            .evaluate_for_environment(
                &project_id,
                &req.target_environment,
                branch.as_deref(),
                release_intent_id.as_ref(),
                artifact_id.as_ref(),
            )
            .await
            .context("evaluate policies")
            .to_internal_error()?;

        let all_passed = evaluations.iter().all(|e| e.passed);

        Ok(Response::new(EvaluatePoliciesResponse {
            evaluations: evaluations.into_iter().map(eval_to_grpc).collect(),
            all_passed,
        }))
    }

    async fn external_approve_release(
        &self,
        request: tonic::Request<ExternalApproveReleaseRequest>,
    ) -> Result<Response<ExternalApproveReleaseResponse>, tonic::Status> {
        let actor = authorize::extract_actor(&request)?;

        let user_id = match &actor {
            Actor::User { user_id } => *user_id,
            _ => {
                return Err(tonic::Status::permission_denied(
                    "only users can approve releases",
                ));
            }
        };

        let req = request.into_inner();

        let project = req
            .project
            .context("project is required")
            .to_internal_error()?;

        let _authz = authorize::require_project_access(
            &self.db,
            &actor,
            &project,
            authorize::OrgRole::Member,
        )
        .await?;

        let project_id = self
            .releases
            .get_project_id(&project.organisation, &project.project)
            .await
            .context("resolve project")
            .to_internal_error()?;

        let release_intent_id: uuid::Uuid = req
            .release_intent_id
            .parse()
            .context("invalid release_intent_id")
            .to_internal_error()?;

        authorize::require_intent_in_project(
            &self.db,
            release_intent_id,
            &project.organisation,
            &project.project,
        )
        .await?;

        if !req.force_bypass {
            let intent_actor = self
                .policies
                .get_intent_actor_id(&release_intent_id)
                .await
                .context("get intent actor")
                .to_internal_error()?;

            if intent_actor == Some(user_id) {
                tracing::warn!(
                    %user_id,
                    %release_intent_id,
                    "approval denied: user is the release author"
                );
                return Err(tonic::Status::permission_denied(
                    "cannot approve your own release intent",
                ));
            }
        }

        let policy = self
            .policies
            .find_approval_policy_for_environment(&project_id, &req.target_environment)
            .await
            .context("find approval policy")
            .to_internal_error()?
            .ok_or_else(|| {
                tracing::warn!(
                    target_environment = %req.target_environment,
                    "no approval policy found for environment"
                );
                tonic::Status::not_found("no approval policy found for environment")
            })?;

        let required_approvals = policy
            .config
            .get("required_approvals")
            .and_then(|v| v.as_i64())
            .unwrap_or(1) as i32;

        let user_profile = self
            .users
            .get_user(user_id)
            .await
            .context("get user profile")
            .to_internal_error()?;

        let username = user_profile
            .map(|u| u.username)
            .unwrap_or_else(|| user_id.to_string());

        self.policies
            .record_approval_decision(
                &release_intent_id,
                &policy.id,
                &req.target_environment,
                &user_id,
                &username,
                "approved",
                req.comment.as_deref(),
            )
            .await
            .context("record approval decision")
            .to_internal_error()?;

        let _ = self
            .nats
            .publish(
                "forest.intent.evaluate",
                release_intent_id.to_string().into(),
            )
            .await;

        let state_info = self
            .policies
            .get_approval_state_info(
                &release_intent_id,
                &req.target_environment,
                required_approvals,
            )
            .await
            .context("get approval state")
            .to_internal_error()?;

        Ok(Response::new(ExternalApproveReleaseResponse {
            state: Some(ExternalApprovalState {
                required_approvals: state_info.required_approvals,
                current_approvals: state_info.current_approvals,
                decisions: state_info
                    .decisions
                    .into_iter()
                    .map(|d| ExternalApprovalDecisionEntry {
                        user_id: d.user_id,
                        username: d.username,
                        decision: d.decision,
                        decided_at: d.decided_at,
                        comment: d.comment,
                    })
                    .collect(),
            }),
        }))
    }

    async fn external_reject_release(
        &self,
        request: tonic::Request<ExternalRejectReleaseRequest>,
    ) -> Result<Response<ExternalRejectReleaseResponse>, tonic::Status> {
        let actor = authorize::extract_actor(&request)?;

        let user_id = match &actor {
            Actor::User { user_id } => *user_id,
            _ => {
                return Err(tonic::Status::permission_denied(
                    "only users can reject releases",
                ));
            }
        };

        let req = request.into_inner();

        let project = req
            .project
            .context("project is required")
            .to_internal_error()?;

        let _authz = authorize::require_project_access(
            &self.db,
            &actor,
            &project,
            authorize::OrgRole::Member,
        )
        .await?;

        let project_id = self
            .releases
            .get_project_id(&project.organisation, &project.project)
            .await
            .context("resolve project")
            .to_internal_error()?;

        let release_intent_id: uuid::Uuid = req
            .release_intent_id
            .parse()
            .context("invalid release_intent_id")
            .to_internal_error()?;

        authorize::require_intent_in_project(
            &self.db,
            release_intent_id,
            &project.organisation,
            &project.project,
        )
        .await?;

        let policy = self
            .policies
            .find_approval_policy_for_environment(&project_id, &req.target_environment)
            .await
            .context("find approval policy")
            .to_internal_error()?
            .ok_or_else(|| {
                tracing::warn!(
                    target_environment = %req.target_environment,
                    "no approval policy found for environment"
                );
                tonic::Status::not_found("no approval policy found for environment")
            })?;

        let required_approvals = policy
            .config
            .get("required_approvals")
            .and_then(|v| v.as_i64())
            .unwrap_or(1) as i32;

        let user_profile = self
            .users
            .get_user(user_id)
            .await
            .context("get user profile")
            .to_internal_error()?;

        let username = user_profile
            .map(|u| u.username)
            .unwrap_or_else(|| user_id.to_string());

        self.policies
            .record_approval_decision(
                &release_intent_id,
                &policy.id,
                &req.target_environment,
                &user_id,
                &username,
                "rejected",
                req.comment.as_deref(),
            )
            .await
            .context("record rejection decision")
            .to_internal_error()?;

        let _ = self
            .nats
            .publish(
                "forest.intent.evaluate",
                release_intent_id.to_string().into(),
            )
            .await;

        let state_info = self
            .policies
            .get_approval_state_info(
                &release_intent_id,
                &req.target_environment,
                required_approvals,
            )
            .await
            .context("get approval state")
            .to_internal_error()?;

        Ok(Response::new(ExternalRejectReleaseResponse {
            state: Some(ExternalApprovalState {
                required_approvals: state_info.required_approvals,
                current_approvals: state_info.current_approvals,
                decisions: state_info
                    .decisions
                    .into_iter()
                    .map(|d| ExternalApprovalDecisionEntry {
                        user_id: d.user_id,
                        username: d.username,
                        decision: d.decision,
                        decided_at: d.decided_at,
                        comment: d.comment,
                    })
                    .collect(),
            }),
        }))
    }

    async fn get_external_approval_state(
        &self,
        request: tonic::Request<GetExternalApprovalStateRequest>,
    ) -> Result<Response<GetExternalApprovalStateResponse>, tonic::Status> {
        let actor = authorize::extract_actor(&request)?;
        let req = request.into_inner();

        let project = req
            .project
            .context("project is required")
            .to_internal_error()?;

        let _authz = authorize::require_project_access(
            &self.db,
            &actor,
            &project,
            authorize::OrgRole::Member,
        )
        .await?;

        let project_id = self
            .releases
            .get_project_id(&project.organisation, &project.project)
            .await
            .context("resolve project")
            .to_internal_error()?;

        let release_intent_id: uuid::Uuid = req
            .release_intent_id
            .parse()
            .context("invalid release_intent_id")
            .to_internal_error()?;

        authorize::require_intent_in_project(
            &self.db,
            release_intent_id,
            &project.organisation,
            &project.project,
        )
        .await?;

        let policy = self
            .policies
            .find_approval_policy_for_environment(&project_id, &req.target_environment)
            .await
            .context("find approval policy")
            .to_internal_error()?
            .ok_or_else(|| {
                tracing::warn!(
                    target_environment = %req.target_environment,
                    "no approval policy found for environment"
                );
                tonic::Status::not_found("no approval policy found for environment")
            })?;

        let required_approvals = policy
            .config
            .get("required_approvals")
            .and_then(|v| v.as_i64())
            .unwrap_or(1) as i32;

        let state_info = self
            .policies
            .get_approval_state_info(
                &release_intent_id,
                &req.target_environment,
                required_approvals,
            )
            .await
            .context("get approval state")
            .to_internal_error()?;

        Ok(Response::new(GetExternalApprovalStateResponse {
            state: Some(ExternalApprovalState {
                required_approvals: state_info.required_approvals,
                current_approvals: state_info.current_approvals,
                decisions: state_info
                    .decisions
                    .into_iter()
                    .map(|d| ExternalApprovalDecisionEntry {
                        user_id: d.user_id,
                        username: d.username,
                        decision: d.decision,
                        decided_at: d.decided_at,
                        comment: d.comment,
                    })
                    .collect(),
            }),
        }))
    }
}
