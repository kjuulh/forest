use std::collections::HashMap;

use anyhow::Context;
use forest_grpc_interface::{
    DeployStageConfig, GateStageConfig, GateTimeoutBehaviour, HealthStatus, PipelineStage,
    PlanStageConfig, PolicyRoute, PolicyStageConfig, SignalRequirement, WaitStageConfig,
    pipeline_stage,
};
use serde::Deserialize;

use crate::state::State;

mod create;
mod delete;
mod list;
mod update;

#[derive(clap::Parser)]
pub struct PipelineCommand {
    #[command(subcommand)]
    commands: Commands,
}

#[derive(clap::Subcommand)]
enum Commands {
    /// Create a new release pipeline
    Create(create::CreateCommand),
    /// List release pipelines for a project
    List(list::ListCommand),
    /// Update a release pipeline
    Update(update::UpdateCommand),
    /// Delete a release pipeline
    Delete(delete::DeleteCommand),
}

impl PipelineCommand {
    pub fn is_mutation(&self) -> bool {
        !matches!(self.commands, Commands::List(_))
    }

    pub async fn execute(&self, state: &State) -> anyhow::Result<()> {
        match &self.commands {
            Commands::Create(cmd) => cmd.execute(state).await,
            Commands::List(cmd) => cmd.execute(state).await,
            Commands::Update(cmd) => cmd.execute(state).await,
            Commands::Delete(cmd) => cmd.execute(state).await,
        }
    }
}

#[derive(Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
enum JsonStageConfig {
    Deploy {
        environment: String,
    },
    Wait {
        duration_seconds: i64,
    },
    Plan {
        environment: String,
        #[serde(default)]
        auto_approve: bool,
        #[serde(default)]
        destroy: bool,
        #[serde(default)]
        approval_policies: Vec<String>,
        #[serde(default)]
        approval_policy_mode: String,
        #[serde(default)]
        approvers: Vec<String>,
    },
    Gate {
        requires: Vec<JsonSignalRequirement>,
        timeout_seconds: i64,
        #[serde(default)]
        on_timeout: JsonGateTimeout,
    },
    Policy {
        policies: Vec<String>,
        #[serde(default)]
        routes: HashMap<String, Vec<String>>,
        #[serde(default)]
        default_route: Option<String>,
        #[serde(default)]
        mode: String,
    },
}

#[derive(Deserialize)]
pub struct JsonSignalRequirement {
    signal: String,
    #[serde(default, rename = "in")]
    accept: Vec<String>,
}

#[derive(Deserialize, Default, Clone, Copy)]
#[serde(rename_all = "snake_case")]
pub enum JsonGateTimeout {
    #[default]
    Fail,
    Proceed,
}

#[derive(Deserialize)]
struct JsonStageDefinition {
    #[serde(default)]
    depends_on: Vec<String>,
    #[serde(flatten)]
    config: JsonStageConfig,
}

fn health_status_from_str(s: &str) -> i32 {
    match s.to_ascii_uppercase().as_str() {
        "HEALTHY" => HealthStatus::Healthy as i32,
        "PROGRESSING" => HealthStatus::Progressing as i32,
        "DEGRADED" => HealthStatus::Degraded as i32,
        "UNHEALTHY" => HealthStatus::Unhealthy as i32,
        "MISSING" => HealthStatus::Missing as i32,
        _ => HealthStatus::Unspecified as i32,
    }
}

fn health_status_str(v: i32) -> &'static str {
    match HealthStatus::try_from(v) {
        Ok(HealthStatus::Healthy) => "HEALTHY",
        Ok(HealthStatus::Progressing) => "PROGRESSING",
        Ok(HealthStatus::Degraded) => "DEGRADED",
        Ok(HealthStatus::Unhealthy) => "UNHEALTHY",
        Ok(HealthStatus::Missing) => "MISSING",
        _ => "UNSPECIFIED",
    }
}

pub fn parse_stages_from_json(json: &str) -> anyhow::Result<Vec<PipelineStage>> {
    let stages: HashMap<String, JsonStageDefinition> =
        serde_json::from_str(json).context("invalid stages JSON")?;

    let proto_stages = stages
        .into_iter()
        .map(|(id, def)| {
            let config = match def.config {
                JsonStageConfig::Deploy { environment } => {
                    pipeline_stage::Config::Deploy(DeployStageConfig { environment })
                }
                JsonStageConfig::Wait { duration_seconds } => {
                    pipeline_stage::Config::Wait(WaitStageConfig { duration_seconds })
                }
                JsonStageConfig::Plan {
                    environment,
                    auto_approve,
                    destroy,
                    approval_policies,
                    approval_policy_mode,
                    approvers,
                } => pipeline_stage::Config::Plan(PlanStageConfig {
                    environment,
                    auto_approve,
                    destroy,
                    approval_policies,
                    approval_policy_mode,
                    approvers,
                }),
                JsonStageConfig::Gate {
                    requires,
                    timeout_seconds,
                    on_timeout,
                } => pipeline_stage::Config::Gate(GateStageConfig {
                    requires: requires
                        .into_iter()
                        .map(|r| SignalRequirement {
                            signal: r.signal,
                            accept: r.accept.iter().map(|s| health_status_from_str(s)).collect(),
                        })
                        .collect(),
                    timeout_seconds,
                    on_timeout: match on_timeout {
                        JsonGateTimeout::Fail => GateTimeoutBehaviour::Fail as i32,
                        JsonGateTimeout::Proceed => GateTimeoutBehaviour::Proceed as i32,
                    },
                }),
                JsonStageConfig::Policy {
                    policies,
                    routes,
                    default_route,
                    mode,
                } => pipeline_stage::Config::Policy(PolicyStageConfig {
                    policies,
                    routes: routes
                        .into_iter()
                        .map(|(route, stages)| (route, PolicyRoute { stages }))
                        .collect(),
                    default_route,
                    mode,
                }),
            };

            PipelineStage {
                id,
                depends_on: def.depends_on,
                config: Some(config),
            }
        })
        .collect();

    Ok(proto_stages)
}

pub fn format_stages(stages: &[PipelineStage]) -> String {
    if stages.is_empty() {
        return "(no stages)".to_string();
    }

    let mut parts = Vec::new();
    for s in stages {
        let type_str = match &s.config {
            Some(pipeline_stage::Config::Deploy(c)) => {
                format!("deploy({})", c.environment)
            }
            Some(pipeline_stage::Config::Wait(c)) => {
                format!("wait({}s)", c.duration_seconds)
            }
            Some(pipeline_stage::Config::Plan(c)) => {
                let auto = if c.auto_approve { ", auto" } else { "" };
                let destroy = if c.destroy { ", destroy" } else { "" };
                let policies = if c.approval_policies.is_empty() {
                    String::new()
                } else {
                    let mode = if c.approval_policy_mode.is_empty() {
                        "shadow"
                    } else {
                        c.approval_policy_mode.as_str()
                    };
                    format!(", policies {} ({mode})", c.approval_policies.join("+"))
                };
                let approvers = if c.approvers.is_empty() {
                    String::new()
                } else {
                    format!(", approvers {}", c.approvers.join("+"))
                };
                format!(
                    "plan({}{}{}{}{})",
                    c.environment, destroy, auto, policies, approvers
                )
            }
            Some(pipeline_stage::Config::Gate(c)) => {
                let reqs: Vec<String> = c
                    .requires
                    .iter()
                    .map(|r| {
                        let accepted: Vec<&str> =
                            r.accept.iter().map(|s| health_status_str(*s)).collect();
                        let accepted = if accepted.is_empty() {
                            "HEALTHY".to_string()
                        } else {
                            accepted.join("|")
                        };
                        format!("{}={}", r.signal, accepted)
                    })
                    .collect();
                format!("gate({}, {}s)", reqs.join(" "), c.timeout_seconds)
            }
            Some(pipeline_stage::Config::Policy(c)) => {
                let mode = if c.mode.is_empty() {
                    "shadow"
                } else {
                    c.mode.as_str()
                };
                let mut routes: Vec<String> = c
                    .routes
                    .iter()
                    .map(|(route, r)| {
                        let default = if c.default_route.as_deref() == Some(route.as_str()) {
                            "*"
                        } else {
                            ""
                        };
                        format!("{route}{default}={}", r.stages.join("+"))
                    })
                    .collect();
                routes.sort();
                let routes = if routes.is_empty() {
                    String::new()
                } else {
                    format!(", routes {}", routes.join(" "))
                };
                format!("policy({}{routes} ({mode}))", c.policies.join("+"))
            }
            None => "unknown".to_string(),
        };

        let deps = if s.depends_on.is_empty() {
            String::new()
        } else {
            format!(" -> [{}]", s.depends_on.join(", "))
        };

        parts.push(format!("{}: {}{}", s.id, type_str, deps));
    }
    parts.join(", ")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_plan_stage_carries_its_approval_policies_to_the_server() {
        let stages = parse_stages_from_json(
            r#"{"plan-prod": {"type": "plan", "environment": "prod",
                "approval_policies": ["image-only"], "approval_policy_mode": "shadow"}}"#,
        )
        .unwrap();
        let Some(pipeline_stage::Config::Plan(plan)) = &stages[0].config else {
            panic!("expected a plan stage");
        };
        assert_eq!(plan.approval_policies, vec!["image-only".to_string()]);
        assert_eq!(plan.approval_policy_mode, "shadow");
        assert_eq!(
            format_stages(&stages),
            "plan-prod: plan(prod, policies image-only (shadow))"
        );
    }

    #[test]
    fn a_policy_stage_carries_its_routes_to_the_server() {
        let stages = parse_stages_from_json(
            r#"{"decide": {"type": "policy", "policies": ["route-by-change"],
                "routes": {"via-staging": ["deploy-staging"], "skip-staging": ["plan-prod"]},
                "default_route": "via-staging", "mode": "shadow"}}"#,
        )
        .unwrap();
        let Some(pipeline_stage::Config::Policy(policy)) = &stages[0].config else {
            panic!("expected a policy stage");
        };
        assert_eq!(policy.policies, vec!["route-by-change".to_string()]);
        assert_eq!(policy.routes["skip-staging"].stages, vec!["plan-prod"]);
        assert_eq!(policy.default_route.as_deref(), Some("via-staging"));
        assert_eq!(
            format_stages(&stages),
            "decide: policy(route-by-change, routes skip-staging=plan-prod \
             via-staging*=deploy-staging (shadow))"
        );
    }

    #[test]
    fn a_plan_stage_without_policies_reads_as_before() {
        let stages =
            parse_stages_from_json(r#"{"plan-prod": {"type": "plan", "environment": "prod"}}"#)
                .unwrap();
        let Some(pipeline_stage::Config::Plan(plan)) = &stages[0].config else {
            panic!("expected a plan stage");
        };
        assert!(plan.approval_policies.is_empty());
        assert_eq!(format_stages(&stages), "plan-prod: plan(prod)");
    }

    #[test]
    fn a_plan_stage_carries_its_approvers_to_the_server() {
        let stages = parse_stages_from_json(
            r#"{"plan-prod": {"type": "plan", "environment": "prod",
                "approvers": ["kjuulh", "admins"]}}"#,
        )
        .unwrap();
        let Some(pipeline_stage::Config::Plan(plan)) = &stages[0].config else {
            panic!("expected a plan stage");
        };
        assert_eq!(plan.approvers, vec!["kjuulh", "admins"]);
        assert_eq!(
            format_stages(&stages),
            "plan-prod: plan(prod, approvers kjuulh+admins)"
        );
    }

    #[test]
    fn a_destroy_plan_stage_says_so() {
        let stages = parse_stages_from_json(
            r#"{"plan-destroy": {"type": "plan", "environment": "dev", "destroy": true}}"#,
        )
        .unwrap();
        assert_eq!(format_stages(&stages), "plan-destroy: plan(dev, destroy)");
    }
}
