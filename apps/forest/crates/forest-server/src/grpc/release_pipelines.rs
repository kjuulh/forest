use anyhow::Context;
use forest_domain::release_pipelines::{
    ApprovalPolicyMode, GateTimeout, PipelineStages, SignalRequirement, StageConfig,
    StageDefinition,
};
use forest_grpc_interface::{
    DeployStageConfig, GateStageConfig, GateTimeoutBehaviour, HealthStatus, PipelineStage,
    PlanStageConfig, SignalRequirement as ProtoSignalRequirement, WaitStageConfig, pipeline_stage,
    release_pipeline_service_server::ReleasePipelineService, *,
};
use forest_persistence::repositories::release_pipelines::PipelineRecord;
use tonic::Response;

use crate::{
    grpc::{artifacts::GrpcErrorExt, authorize},
    services::{
        approvers,
        org_rules::OrgRuleSetRegistryState,
        release_pipeline::{
            CreatePipelineParams, ReleasePipelineRegistryState, UpdatePipelineParams,
        },
        release_registry::ReleaseRegistryState,
    },
    state::State,
};

pub struct ReleasePipelinesServer {
    pub state: State,
}

fn stages_to_proto(stages: &PipelineStages) -> Vec<PipelineStage> {
    stages
        .iter()
        .map(|(id, def)| {
            let config = match &def.config {
                StageConfig::Deploy { environment } => {
                    Some(pipeline_stage::Config::Deploy(DeployStageConfig {
                        environment: environment.clone(),
                    }))
                }
                StageConfig::Wait { duration_seconds } => {
                    Some(pipeline_stage::Config::Wait(WaitStageConfig {
                        duration_seconds: *duration_seconds,
                    }))
                }
                StageConfig::Plan {
                    environment,
                    auto_approve,
                    destroy,
                    approval_policies,
                    approval_policy_mode,
                    approvers,
                } => Some(pipeline_stage::Config::Plan(PlanStageConfig {
                    environment: environment.clone(),
                    auto_approve: *auto_approve,
                    destroy: *destroy,
                    approval_policies: approval_policies.clone(),
                    approval_policy_mode: approval_policy_mode_to_proto(
                        approval_policies,
                        *approval_policy_mode,
                    ),
                    approvers: approvers.clone(),
                })),
                StageConfig::Gate {
                    requires,
                    timeout_seconds,
                    on_timeout,
                } => Some(pipeline_stage::Config::Gate(GateStageConfig {
                    requires: requirements_to_proto(requires),
                    timeout_seconds: *timeout_seconds,
                    on_timeout: gate_timeout_to_proto(on_timeout),
                })),
                StageConfig::Policy {
                    policies,
                    routes,
                    default_route,
                    mode,
                } => Some(pipeline_stage::Config::Policy(policy_to_proto(
                    policies,
                    routes,
                    default_route.as_ref(),
                    *mode,
                ))),
            };

            PipelineStage {
                id: id.clone(),
                depends_on: def.depends_on.clone(),
                config,
            }
        })
        .collect()
}

pub(crate) fn plan_from_proto(stage_id: &str, c: PlanStageConfig) -> anyhow::Result<StageConfig> {
    Ok(StageConfig::Plan {
        environment: c.environment,
        auto_approve: c.auto_approve,
        destroy: c.destroy,
        approval_policies: c.approval_policies,
        approval_policy_mode: ApprovalPolicyMode::parse(stage_id, &c.approval_policy_mode)?,
        approvers: c.approvers,
    })
}

#[allow(clippy::result_large_err)]
pub(crate) async fn require_known_approvers(
    db: &sqlx::PgPool,
    organisation: &str,
    owners: &[(String, &[String])],
) -> Result<(), tonic::Status> {
    for (owner, names) in owners {
        forest_domain::approvers::validate(owner, names)
            .map_err(|e| tonic::Status::invalid_argument(e.to_string()))?;
    }
    if let Some((owner, unknown)) = approvers::first_unknown(db, organisation, owners)
        .await
        .to_internal_error()?
    {
        return Err(tonic::Status::invalid_argument(approvers::unknown_message(
            organisation,
            &owner,
            &unknown,
        )));
    }
    Ok(())
}

pub(crate) fn policy_from_proto(
    stage_id: &str,
    c: PolicyStageConfig,
) -> anyhow::Result<StageConfig> {
    Ok(StageConfig::Policy {
        policies: c.policies,
        routes: c
            .routes
            .into_iter()
            .map(|(route, stages)| (route, stages.stages))
            .collect(),
        default_route: c.default_route,
        mode: ApprovalPolicyMode::parse_field(stage_id, "mode", &c.mode)?,
    })
}

pub(crate) fn policy_to_proto(
    policies: &[String],
    routes: &std::collections::BTreeMap<String, Vec<String>>,
    default_route: Option<&String>,
    mode: ApprovalPolicyMode,
) -> PolicyStageConfig {
    PolicyStageConfig {
        policies: policies.to_vec(),
        routes: routes
            .iter()
            .map(|(route, stages)| {
                (
                    route.clone(),
                    PolicyRoute {
                        stages: stages.clone(),
                    },
                )
            })
            .collect(),
        default_route: default_route.cloned(),
        mode: mode.as_str().to_string(),
    }
}

pub(crate) fn approval_policy_mode_to_proto(
    approval_policies: &[String],
    mode: ApprovalPolicyMode,
) -> String {
    if approval_policies.is_empty() {
        String::new()
    } else {
        mode.as_str().to_string()
    }
}

pub(crate) fn gate_timeout_from_proto(v: i32) -> GateTimeout {
    match GateTimeoutBehaviour::try_from(v) {
        Ok(GateTimeoutBehaviour::Proceed) => GateTimeout::Proceed,
        _ => GateTimeout::Fail,
    }
}

pub(crate) fn gate_timeout_to_proto(t: &GateTimeout) -> i32 {
    match t {
        GateTimeout::Fail => GateTimeoutBehaviour::Fail as i32,
        GateTimeout::Proceed => GateTimeoutBehaviour::Proceed as i32,
    }
}

pub(crate) fn requirements_from_proto(reqs: Vec<ProtoSignalRequirement>) -> Vec<SignalRequirement> {
    reqs.into_iter()
        .map(|r| SignalRequirement {
            signal: r.signal,
            accept: r
                .accept
                .into_iter()
                .filter_map(|s| match HealthStatus::try_from(s) {
                    Ok(HealthStatus::Healthy) => Some("HEALTHY".to_string()),
                    Ok(HealthStatus::Progressing) => Some("PROGRESSING".to_string()),
                    Ok(HealthStatus::Degraded) => Some("DEGRADED".to_string()),
                    Ok(HealthStatus::Unhealthy) => Some("UNHEALTHY".to_string()),
                    Ok(HealthStatus::Missing) => Some("MISSING".to_string()),
                    Ok(HealthStatus::Unspecified) | Err(_) => None,
                })
                .collect(),
        })
        .collect()
}

pub(crate) fn requirements_to_proto(reqs: &[SignalRequirement]) -> Vec<ProtoSignalRequirement> {
    reqs.iter()
        .map(|r| ProtoSignalRequirement {
            signal: r.signal.clone(),
            accept: r
                .accept
                .iter()
                .map(|s| match s.as_str() {
                    "HEALTHY" => HealthStatus::Healthy as i32,
                    "PROGRESSING" => HealthStatus::Progressing as i32,
                    "DEGRADED" => HealthStatus::Degraded as i32,
                    "UNHEALTHY" => HealthStatus::Unhealthy as i32,
                    "MISSING" => HealthStatus::Missing as i32,
                    _ => HealthStatus::Unspecified as i32,
                })
                .collect(),
        })
        .collect()
}

fn stages_from_proto(proto_stages: Vec<PipelineStage>) -> anyhow::Result<PipelineStages> {
    let mut stages = PipelineStages::new();
    for ps in proto_stages {
        if ps.id.is_empty() {
            anyhow::bail!("stage id must not be empty");
        }

        let config = match ps.config {
            Some(pipeline_stage::Config::Deploy(c)) => StageConfig::Deploy {
                environment: c.environment,
            },
            Some(pipeline_stage::Config::Wait(c)) => StageConfig::Wait {
                duration_seconds: c.duration_seconds,
            },
            Some(pipeline_stage::Config::Plan(c)) => plan_from_proto(&ps.id, c)?,
            Some(pipeline_stage::Config::Gate(c)) => StageConfig::Gate {
                requires: requirements_from_proto(c.requires),
                timeout_seconds: c.timeout_seconds,
                on_timeout: gate_timeout_from_proto(c.on_timeout),
            },
            Some(pipeline_stage::Config::Policy(c)) => policy_from_proto(&ps.id, c)?,
            None => anyhow::bail!(
                "stage '{}' is missing a config (deploy, wait, plan, gate or policy)",
                ps.id
            ),
        };

        let def = StageDefinition {
            depends_on: ps.depends_on,
            config,
        };

        if stages.insert(ps.id.clone(), def).is_some() {
            anyhow::bail!("duplicate stage id '{}'", ps.id);
        }
    }
    Ok(stages)
}

fn record_to_grpc(r: PipelineRecord) -> anyhow::Result<ReleasePipeline> {
    let stages = serde_json::from_value(r.stages).context("parse pipeline stages from DB")?;
    Ok(ReleasePipeline {
        id: r.id.to_string(),
        name: r.name,
        enabled: r.enabled,
        stages: stages_to_proto(&stages),
        created_at: r.created_at.to_rfc3339(),
        updated_at: r.updated_at.to_rfc3339(),
    })
}

#[async_trait::async_trait]
impl ReleasePipelineService for ReleasePipelinesServer {
    async fn create_release_pipeline(
        &self,
        request: tonic::Request<CreateReleasePipelineRequest>,
    ) -> Result<Response<CreateReleasePipelineResponse>, tonic::Status> {
        let actor = authorize::extract_actor(&request)?;
        let req = request.into_inner();

        let project = req
            .project
            .context("project is required")
            .to_internal_error()?;

        authorize::require_project_access(
            &self.state.db,
            &actor,
            &project,
            authorize::OrgRole::Member,
        )
        .await?;

        let project_id = self
            .state
            .release_registry()
            .get_project_id(&project.organisation, &project.project)
            .await
            .context("resolve project")
            .to_internal_error()?;

        let stages = stages_from_proto(req.stages)
            .context("invalid stages")
            .to_internal_error()?;
        require_known_approvers(
            &self.state.db,
            &project.organisation,
            &approvers::of_stages(&stages),
        )
        .await?;

        let rec = self
            .state
            .release_pipeline_registry()
            .create(CreatePipelineParams {
                project_id,
                name: req.name,
                stages,
            })
            .await
            .context("create release pipeline")
            .to_internal_error()?;

        Ok(Response::new(CreateReleasePipelineResponse {
            pipeline: Some(record_to_grpc(rec).to_internal_error()?),
        }))
    }

    async fn update_release_pipeline(
        &self,
        request: tonic::Request<UpdateReleasePipelineRequest>,
    ) -> Result<Response<UpdateReleasePipelineResponse>, tonic::Status> {
        let actor = authorize::extract_actor(&request)?;
        let req = request.into_inner();

        let project = req
            .project
            .context("project is required")
            .to_internal_error()?;

        authorize::require_project_access(
            &self.state.db,
            &actor,
            &project,
            authorize::OrgRole::Member,
        )
        .await?;

        let project_id = self
            .state
            .release_registry()
            .get_project_id(&project.organisation, &project.project)
            .await
            .context("resolve project")
            .to_internal_error()?;

        let stages = if req.update_stages {
            Some(
                stages_from_proto(req.stages)
                    .context("invalid stages")
                    .to_internal_error()?,
            )
        } else {
            None
        };
        if let Some(stages) = &stages {
            require_known_approvers(
                &self.state.db,
                &project.organisation,
                &approvers::of_stages(stages),
            )
            .await?;
        }

        let rec = self
            .state
            .release_pipeline_registry()
            .update(
                &project_id,
                &req.name,
                UpdatePipelineParams {
                    enabled: req.enabled,
                    stages,
                },
            )
            .await
            .context("update release pipeline")
            .to_internal_error()?;

        self.state
            .org_rule_set_registry()
            .detach(
                forest_domain::org_presets::rules::RESOURCE_RELEASE_PIPELINE,
                rec.id,
            )
            .await
            .to_internal_error()?;

        Ok(Response::new(UpdateReleasePipelineResponse {
            pipeline: Some(record_to_grpc(rec).to_internal_error()?),
        }))
    }

    async fn delete_release_pipeline(
        &self,
        request: tonic::Request<DeleteReleasePipelineRequest>,
    ) -> Result<Response<DeleteReleasePipelineResponse>, tonic::Status> {
        let actor = authorize::extract_actor(&request)?;
        let req = request.into_inner();

        let project = req
            .project
            .context("project is required")
            .to_internal_error()?;

        authorize::require_project_access(
            &self.state.db,
            &actor,
            &project,
            authorize::OrgRole::Member,
        )
        .await?;

        let project_id = self
            .state
            .release_registry()
            .get_project_id(&project.organisation, &project.project)
            .await
            .context("resolve project")
            .to_internal_error()?;

        self.state
            .release_pipeline_registry()
            .delete(&project_id, &req.name)
            .await
            .context("delete release pipeline")
            .to_internal_error()?;

        self.state
            .org_rule_set_registry()
            .reconcile_project(&project.organisation, &project.project)
            .await
            .context("reconcile org rule sets for project")
            .to_internal_error()?;

        Ok(Response::new(DeleteReleasePipelineResponse {}))
    }

    async fn list_release_pipelines(
        &self,
        request: tonic::Request<ListReleasePipelinesRequest>,
    ) -> Result<Response<ListReleasePipelinesResponse>, tonic::Status> {
        let actor = authorize::extract_actor(&request)?;
        let req = request.into_inner();

        let project = req
            .project
            .context("project is required")
            .to_internal_error()?;

        authorize::require_project_access(
            &self.state.db,
            &actor,
            &project,
            authorize::OrgRole::Member,
        )
        .await?;

        let project_id = self
            .state
            .release_registry()
            .get_project_id(&project.organisation, &project.project)
            .await
            .context("resolve project")
            .to_internal_error()?;

        let recs = self
            .state
            .release_pipeline_registry()
            .list(&project_id)
            .await
            .context("list release pipelines")
            .to_internal_error()?;

        let pipelines = recs
            .into_iter()
            .map(record_to_grpc)
            .collect::<anyhow::Result<Vec<_>>>()
            .to_internal_error()?;

        Ok(Response::new(ListReleasePipelinesResponse { pipelines }))
    }
}
