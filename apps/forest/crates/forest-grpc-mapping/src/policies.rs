use anyhow::Context;
use forest_domain::policies::{
    aggregate::UpdatePolicyConfigParams,
    config::{self, PolicyConfig, PolicyType},
};
use forest_grpc_interface::{
    BranchRestrictionConfig, ExternalApprovalConfig, Policy, Project, SoakTimeConfig,
    SupersedePendingConfig, create_policy_request, policy::Config, update_policy_request,
};
use forest_persistence::repositories::{policies::PolicyRecord, projects::ProjectsError};
use tonic::Status;

use crate::error::legacy_internal_status;

#[allow(clippy::result_large_err)]
pub fn required_project(project: Option<Project>) -> Result<Project, Status> {
    project
        .context("project is required")
        .map_err(legacy_internal_status)
}

pub fn project_status(error: ProjectsError) -> Status {
    let error = anyhow::Error::new(error).context("resolve project");
    if let Some(ProjectsError::NotFound(message)) = error.downcast_ref::<ProjectsError>() {
        tracing::debug!(target: "forest_server::grpc::artifacts", "grpc not found: {error:#}");
        Status::not_found(message.as_str())
    } else {
        legacy_internal_status(error)
    }
}

fn type_to_proto(policy_type: PolicyType) -> i32 {
    match policy_type {
        PolicyType::SoakTime => 1,
        PolicyType::BranchRestriction => 2,
        PolicyType::Approval => 3,
        PolicyType::SupersedePending => 4,
    }
}

pub fn to_proto(record: PolicyRecord) -> Policy {
    let (policy_type, config) = PolicyConfig::from_record(&record.policy_type, &record.config)
        .ok()
        .map_or((0, None), |config| {
            (
                type_to_proto(config.policy_type()),
                Some(config_to_proto(config)),
            )
        });
    Policy {
        id: record.id.to_string(),
        name: record.name,
        enabled: record.enabled,
        policy_type,
        config,
        created_at: record.created_at.to_rfc3339(),
        updated_at: record.updated_at.to_rfc3339(),
    }
}

fn config_to_proto(config: PolicyConfig) -> Config {
    match config {
        PolicyConfig::SoakTime(c) => Config::SoakTime(SoakTimeConfig {
            source_environment: c.source_environment,
            target_environment: c.target_environment,
            duration_seconds: c.duration_seconds,
        }),
        PolicyConfig::BranchRestriction(c) => Config::BranchRestriction(BranchRestrictionConfig {
            target_environment: c.target_environment,
            branch_pattern: c.branch_pattern,
        }),
        PolicyConfig::Approval(c) => Config::ExternalApproval(ExternalApprovalConfig {
            target_environment: c.target_environment,
            required_approvals: c.required_approvals,
            approvers: c.approvers,
        }),
        PolicyConfig::SupersedePending(c) => Config::SupersedePending(SupersedePendingConfig {
            target_environment: c.target_environment,
            same_branch_only: c.same_branch_only,
            cancel_in_progress: c.cancel_in_progress,
        }),
    }
}

#[allow(clippy::result_large_err)]
pub fn create_config(
    policy_type: i32,
    config: Option<create_policy_request::Config>,
) -> Result<PolicyConfig, Status> {
    use create_policy_request::Config as Input;
    match (policy_type, config) {
        (1, Some(Input::SoakTime(c))) => Ok(soak_time(c)),
        (2, Some(Input::BranchRestriction(c))) => Ok(branch_restriction(c)),
        (3, Some(Input::ExternalApproval(c))) => Ok(approval(c)),
        (4, Some(Input::SupersedePending(c))) => Ok(supersede_pending(c)),
        (_, None) => Err(legacy_internal_status(anyhow::anyhow!(
            "config is required"
        ))),
        _ => Err(legacy_internal_status(anyhow::anyhow!(
            "policy_type and config must match"
        ))),
    }
}

pub fn update_config(config: update_policy_request::Config) -> PolicyConfig {
    use update_policy_request::Config as Input;
    match config {
        Input::SoakTime(c) => soak_time(c),
        Input::BranchRestriction(c) => branch_restriction(c),
        Input::ExternalApproval(c) => approval(c),
        Input::SupersedePending(c) => supersede_pending(c),
    }
}

#[allow(clippy::result_large_err)]
pub fn config_params(config: &PolicyConfig) -> Result<UpdatePolicyConfigParams, Status> {
    Ok(UpdatePolicyConfigParams {
        policy_type: config.policy_type().as_str().to_string(),
        config: config.to_json().map_err(legacy_internal_status)?,
    })
}

fn soak_time(c: SoakTimeConfig) -> PolicyConfig {
    PolicyConfig::SoakTime(config::SoakTimeConfig {
        source_environment: c.source_environment,
        target_environment: c.target_environment,
        duration_seconds: c.duration_seconds,
    })
}

fn branch_restriction(c: BranchRestrictionConfig) -> PolicyConfig {
    PolicyConfig::BranchRestriction(config::BranchRestrictionConfig {
        target_environment: c.target_environment,
        branch_pattern: c.branch_pattern,
    })
}

fn approval(c: ExternalApprovalConfig) -> PolicyConfig {
    PolicyConfig::Approval(config::ApprovalConfig {
        target_environment: c.target_environment,
        required_approvals: c.required_approvals,
        approvers: c.approvers,
    })
}

fn supersede_pending(c: SupersedePendingConfig) -> PolicyConfig {
    PolicyConfig::SupersedePending(config::SupersedePendingConfig {
        target_environment: c.target_environment,
        same_branch_only: c.same_branch_only,
        cancel_in_progress: c.cancel_in_progress,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use tonic::Code;

    #[test]
    fn a_missing_project_is_not_found_but_a_lookup_failure_is_internal() {
        let missing = project_status(ProjectsError::NotFound(
            "project not found: acme/web".into(),
        ));
        assert_eq!(missing.code(), Code::NotFound);
        assert_eq!(missing.message(), "project not found: acme/web");

        let failed = project_status(ProjectsError::Internal(anyhow::anyhow!(
            "database unavailable"
        )));
        assert_eq!(failed.code(), Code::Internal);
        assert_eq!(failed.message(), "resolve project");
    }

    #[test]
    fn malformed_stored_config_does_not_hide_the_policy() {
        let record = PolicyRecord {
            id: uuid::Uuid::from_u128(1),
            project_id: uuid::Uuid::from_u128(2),
            name: "broken".into(),
            enabled: false,
            policy_type: "approval".into(),
            config: serde_json::json!({"target_environment": "prod", "required_approvals": "two"}),
            created_at: chrono::DateTime::UNIX_EPOCH,
            updated_at: chrono::DateTime::UNIX_EPOCH,
        };

        let policy = to_proto(record);
        assert_eq!(policy.name, "broken");
        assert_eq!(policy.policy_type, 0);
        assert!(policy.config.is_none());
    }
}
