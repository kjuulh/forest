use anyhow::Context;
use forest_domain::release_pipelines::{
    ApprovalPolicyMode, GateTimeout, PipelineStages, SignalRequirement, StageConfig,
    StageDefinition,
};
use forest_grpc_interface::{
    DeployStageConfig, GateStageConfig, GateTimeoutBehaviour, HealthStatus, PipelineStage,
    PlanStageConfig, PolicyRoute, PolicyStageConfig, ReleasePipeline,
    SignalRequirement as ProtoSignalRequirement, WaitStageConfig, pipeline_stage,
};
use forest_persistence::repositories::release_pipelines::PipelineRecord;

pub fn record_to_proto(r: PipelineRecord) -> anyhow::Result<ReleasePipeline> {
    let stages = serde_json::from_value(r.stages).context("parse pipeline stages from DB")?;
    Ok(ReleasePipeline {
        id: r.id.to_string(),
        name: r.name,
        enabled: r.enabled,
        stages: stages_to_proto(stages),
        created_at: r.created_at.to_rfc3339(),
        updated_at: r.updated_at.to_rfc3339(),
    })
}

pub fn stages_from_proto(stages: Vec<PipelineStage>) -> anyhow::Result<PipelineStages> {
    parse_stages(stages, " (deploy, wait, plan, gate or policy)")
}

pub(crate) fn preset_stages_from_proto(
    stages: Vec<PipelineStage>,
) -> anyhow::Result<PipelineStages> {
    parse_stages(stages, "")
}

fn parse_stages(
    proto_stages: Vec<PipelineStage>,
    missing_config_hint: &str,
) -> anyhow::Result<PipelineStages> {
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
            None => anyhow::bail!("stage '{}' is missing a config{missing_config_hint}", ps.id),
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

pub fn stages_to_proto(stages: PipelineStages) -> Vec<PipelineStage> {
    stages
        .into_iter()
        .map(|(id, def)| {
            let config = match def.config {
                StageConfig::Deploy { environment } => {
                    Some(pipeline_stage::Config::Deploy(DeployStageConfig {
                        environment,
                    }))
                }
                StageConfig::Wait { duration_seconds } => {
                    Some(pipeline_stage::Config::Wait(WaitStageConfig {
                        duration_seconds,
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
                    environment,
                    auto_approve,
                    destroy,
                    approval_policy_mode: approval_policy_mode_to_proto(
                        &approval_policies,
                        approval_policy_mode,
                    ),
                    approval_policies,
                    approvers,
                })),
                StageConfig::Gate {
                    requires,
                    timeout_seconds,
                    on_timeout,
                } => Some(pipeline_stage::Config::Gate(GateStageConfig {
                    requires: requirements_to_proto(&requires),
                    timeout_seconds,
                    on_timeout: gate_timeout_to_proto(&on_timeout),
                })),
                StageConfig::Policy {
                    policies,
                    routes,
                    default_route,
                    mode,
                } => Some(pipeline_stage::Config::Policy(policy_to_proto(
                    &policies,
                    &routes,
                    default_route.as_ref(),
                    mode,
                ))),
            };
            PipelineStage {
                id,
                depends_on: def.depends_on,
                config,
            }
        })
        .collect()
}

fn plan_from_proto(stage_id: &str, c: PlanStageConfig) -> anyhow::Result<StageConfig> {
    Ok(StageConfig::Plan {
        environment: c.environment,
        auto_approve: c.auto_approve,
        destroy: c.destroy,
        approval_policies: c.approval_policies,
        approval_policy_mode: ApprovalPolicyMode::parse(stage_id, &c.approval_policy_mode)?,
        approvers: c.approvers,
    })
}

fn policy_from_proto(stage_id: &str, c: PolicyStageConfig) -> anyhow::Result<StageConfig> {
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

fn policy_to_proto(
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

fn approval_policy_mode_to_proto(approval_policies: &[String], mode: ApprovalPolicyMode) -> String {
    if approval_policies.is_empty() {
        String::new()
    } else {
        mode.as_str().to_string()
    }
}

fn gate_timeout_from_proto(v: i32) -> GateTimeout {
    match GateTimeoutBehaviour::try_from(v) {
        Ok(GateTimeoutBehaviour::Proceed) => GateTimeout::Proceed,
        _ => GateTimeout::Fail,
    }
}

fn gate_timeout_to_proto(t: &GateTimeout) -> i32 {
    match t {
        GateTimeout::Fail => GateTimeoutBehaviour::Fail as i32,
        GateTimeout::Proceed => GateTimeoutBehaviour::Proceed as i32,
    }
}

fn requirements_from_proto(reqs: Vec<ProtoSignalRequirement>) -> Vec<SignalRequirement> {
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

fn requirements_to_proto(reqs: &[SignalRequirement]) -> Vec<ProtoSignalRequirement> {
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn missing_stage_config_keeps_the_endpoint_specific_message() {
        let stage = PipelineStage {
            id: "prod".into(),
            ..Default::default()
        };
        let error = preset_stages_from_proto(vec![stage.clone()]).unwrap_err();
        assert_eq!(error.to_string(), "stage 'prod' is missing a config");
        let error = stages_from_proto(vec![stage]).unwrap_err();
        assert_eq!(
            error.to_string(),
            "stage 'prod' is missing a config (deploy, wait, plan, gate or policy)"
        );
    }
}
