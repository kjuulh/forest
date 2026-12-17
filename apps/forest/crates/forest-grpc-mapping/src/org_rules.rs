use anyhow::Context;
use forest_domain::{
    org_presets::rules::{
        OrgRuleSetInput, OrgRuleSetRecord, StoredOrgPolicyRule as SvcOrgPolicyRule,
        StoredOrgReleasePipelineRule as SvcOrgReleasePipelineRule,
        StoredOrgTriggerRule as SvcOrgTriggerRule,
    },
    policies::config as policy_config,
    preset_selection::ProjectSelector as SvcProjectSelector,
};
use forest_grpc_interface::{
    BranchRestrictionConfig, ExternalApprovalConfig, OrgPolicyRule, OrgReleasePipelineRule,
    OrgRuleSet, OrgTriggerRule, ProjectSelector, SoakTimeConfig, SupersedePendingConfig,
    org_policy_rule,
};
use forest_persistence::repositories::approvers::ApproverCheckError;
use tonic::Status;

use crate::{
    error::{approver_status, legacy_internal_status},
    release_pipelines::{preset_stages_from_proto, stages_to_proto},
};

#[allow(clippy::result_large_err)]
pub fn input_from_proto(rule_set: Option<OrgRuleSet>) -> Result<OrgRuleSetInput, Status> {
    rule_set
        .context("rule_set is required")
        .and_then(parse_input)
        .map_err(legacy_internal_status)
}

pub fn write_status(error: anyhow::Error) -> Status {
    match error.downcast::<ApproverCheckError>() {
        Ok(error) => approver_status(error),
        Err(error) => legacy_internal_status(error),
    }
}

fn parse_input(rule_set: OrgRuleSet) -> anyhow::Result<OrgRuleSetInput> {
    if rule_set.organisation.trim().is_empty() {
        anyhow::bail!("organisation is required");
    }
    if rule_set.name.trim().is_empty() {
        anyhow::bail!("name is required");
    }
    let policies = rule_set
        .policies
        .into_iter()
        .map(policy_from_proto)
        .collect::<anyhow::Result<Vec<_>>>()?;
    let triggers = rule_set
        .triggers
        .into_iter()
        .map(trigger_from_proto)
        .collect();
    let release_pipelines = rule_set
        .release_pipelines
        .into_iter()
        .map(pipeline_from_proto)
        .collect::<anyhow::Result<Vec<_>>>()?;
    Ok(OrgRuleSetInput {
        organisation: rule_set.organisation,
        name: rule_set.name,
        enabled: rule_set.enabled,
        selector: selector_from_proto(rule_set.selector),
        policies,
        triggers,
        release_pipelines,
    })
}

fn selector_from_proto(selector: Option<ProjectSelector>) -> SvcProjectSelector {
    let selector = selector.unwrap_or_default();
    SvcProjectSelector {
        include_projects: selector.include_projects,
        exclude_projects: selector.exclude_projects,
        name_regex: selector.name_regex,
        metadata_match: selector.metadata_match.into_iter().collect(),
        tags: selector.tags,
    }
}

fn selector_to_proto(selector: SvcProjectSelector) -> ProjectSelector {
    ProjectSelector {
        include_projects: selector.include_projects,
        exclude_projects: selector.exclude_projects,
        name_regex: selector.name_regex,
        metadata_match: selector.metadata_match.into_iter().collect(),
        tags: selector.tags,
    }
}

fn policy_from_proto(rule: OrgPolicyRule) -> anyhow::Result<SvcOrgPolicyRule> {
    let (policy_type, config) = match (rule.policy_type, rule.config) {
        (1, Some(org_policy_rule::Config::SoakTime(c))) => (
            "soak_time".to_string(),
            serde_json::to_value(policy_config::SoakTimeConfig {
                source_environment: c.source_environment,
                target_environment: c.target_environment,
                duration_seconds: c.duration_seconds,
            })?,
        ),
        (2, Some(org_policy_rule::Config::BranchRestriction(c))) => (
            "branch_restriction".to_string(),
            serde_json::to_value(policy_config::BranchRestrictionConfig {
                target_environment: c.target_environment,
                branch_pattern: c.branch_pattern,
            })?,
        ),
        (3, Some(org_policy_rule::Config::ExternalApproval(c))) => (
            "approval".to_string(),
            serde_json::to_value(policy_config::ApprovalConfig {
                target_environment: c.target_environment,
                required_approvals: c.required_approvals,
                approvers: c.approvers,
            })?,
        ),
        (4, Some(org_policy_rule::Config::SupersedePending(c))) => (
            "supersede_pending".to_string(),
            serde_json::to_value(policy_config::SupersedePendingConfig {
                target_environment: c.target_environment,
                same_branch_only: c.same_branch_only,
                cancel_in_progress: c.cancel_in_progress,
            })?,
        ),
        (_, None) => anyhow::bail!("org policy rule '{}' is missing config", rule.name),
        _ => anyhow::bail!(
            "org policy rule '{}' policy_type and config do not match",
            rule.name
        ),
    };
    Ok(SvcOrgPolicyRule {
        name: rule.name,
        enabled: rule.enabled,
        policy_type,
        config,
    })
}

fn policy_to_proto(rule: SvcOrgPolicyRule) -> OrgPolicyRule {
    let config = match rule.policy_type.as_str() {
        "soak_time" => serde_json::from_value::<policy_config::SoakTimeConfig>(rule.config)
            .ok()
            .map(|c| {
                org_policy_rule::Config::SoakTime(SoakTimeConfig {
                    source_environment: c.source_environment,
                    target_environment: c.target_environment,
                    duration_seconds: c.duration_seconds,
                })
            }),
        "branch_restriction" => {
            serde_json::from_value::<policy_config::BranchRestrictionConfig>(rule.config)
                .ok()
                .map(|c| {
                    org_policy_rule::Config::BranchRestriction(BranchRestrictionConfig {
                        target_environment: c.target_environment,
                        branch_pattern: c.branch_pattern,
                    })
                })
        }
        "approval" => serde_json::from_value::<policy_config::ApprovalConfig>(rule.config)
            .ok()
            .map(|c| {
                org_policy_rule::Config::ExternalApproval(ExternalApprovalConfig {
                    target_environment: c.target_environment,
                    required_approvals: c.required_approvals,
                    approvers: c.approvers,
                })
            }),
        "supersede_pending" => {
            serde_json::from_value::<policy_config::SupersedePendingConfig>(rule.config)
                .ok()
                .map(|c| {
                    org_policy_rule::Config::SupersedePending(SupersedePendingConfig {
                        target_environment: c.target_environment,
                        same_branch_only: c.same_branch_only,
                        cancel_in_progress: c.cancel_in_progress,
                    })
                })
        }
        _ => None,
    };
    let policy_type = match rule.policy_type.as_str() {
        "soak_time" => 1,
        "branch_restriction" => 2,
        "approval" => 3,
        "supersede_pending" => 4,
        _ => 0,
    };
    OrgPolicyRule {
        name: rule.name,
        enabled: rule.enabled,
        policy_type,
        config,
    }
}

fn trigger_from_proto(rule: OrgTriggerRule) -> SvcOrgTriggerRule {
    SvcOrgTriggerRule {
        name: rule.name,
        enabled: rule.enabled,
        branch_pattern: rule.branch_pattern,
        title_pattern: rule.title_pattern,
        author_pattern: rule.author_pattern,
        commit_message_pattern: rule.commit_message_pattern,
        source_type_pattern: rule.source_type_pattern,
        target_environments: rule.target_environments,
        target_destinations: rule.target_destinations,
        force_release: rule.force_release,
        use_pipeline: rule.use_pipeline,
    }
}

fn trigger_to_proto(rule: SvcOrgTriggerRule) -> OrgTriggerRule {
    OrgTriggerRule {
        name: rule.name,
        enabled: rule.enabled,
        branch_pattern: rule.branch_pattern,
        title_pattern: rule.title_pattern,
        author_pattern: rule.author_pattern,
        commit_message_pattern: rule.commit_message_pattern,
        source_type_pattern: rule.source_type_pattern,
        target_environments: rule.target_environments,
        target_destinations: rule.target_destinations,
        force_release: rule.force_release,
        use_pipeline: rule.use_pipeline,
    }
}

fn pipeline_from_proto(rule: OrgReleasePipelineRule) -> anyhow::Result<SvcOrgReleasePipelineRule> {
    Ok(SvcOrgReleasePipelineRule {
        name: rule.name,
        enabled: rule.enabled,
        stages: preset_stages_from_proto(rule.stages)?,
    })
}

fn pipeline_to_proto(rule: SvcOrgReleasePipelineRule) -> OrgReleasePipelineRule {
    OrgReleasePipelineRule {
        name: rule.name,
        enabled: rule.enabled,
        stages: stages_to_proto(rule.stages),
    }
}

pub fn record_to_proto(record: OrgRuleSetRecord) -> OrgRuleSet {
    OrgRuleSet {
        organisation: record.organisation,
        name: record.name,
        enabled: record.enabled,
        selector: Some(selector_to_proto(record.selector)),
        policies: record.policies.into_iter().map(policy_to_proto).collect(),
        triggers: record.triggers.into_iter().map(trigger_to_proto).collect(),
        release_pipelines: record
            .release_pipelines
            .into_iter()
            .map(pipeline_to_proto)
            .collect(),
        created_at: record.created_at.to_rfc3339(),
        updated_at: record.updated_at.to_rfc3339(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tonic::Code;

    #[test]
    fn invalid_rule_set_shape_remains_internal_with_the_first_validation_message() {
        let err = input_from_proto(None).unwrap_err();
        assert_eq!(
            (err.code(), err.message()),
            (Code::Internal, "rule_set is required")
        );
        let err = input_from_proto(Some(OrgRuleSet {
            organisation: " ".into(),
            ..Default::default()
        }))
        .unwrap_err();
        assert_eq!(
            (err.code(), err.message()),
            (Code::Internal, "organisation is required")
        );
        let err = input_from_proto(Some(OrgRuleSet {
            organisation: "acme".into(),
            ..Default::default()
        }))
        .unwrap_err();
        assert_eq!(
            (err.code(), err.message()),
            (Code::Internal, "name is required")
        );
        let err = input_from_proto(Some(OrgRuleSet {
            organisation: "acme".into(),
            name: "default".into(),
            policies: vec![OrgPolicyRule {
                name: "prod".into(),
                ..Default::default()
            }],
            ..Default::default()
        }))
        .unwrap_err();
        assert_eq!(
            (err.code(), err.message()),
            (Code::Internal, "org policy rule 'prod' is missing config")
        );
    }
}
