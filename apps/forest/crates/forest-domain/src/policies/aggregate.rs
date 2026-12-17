use anyhow::bail;
use mire::{Aggregate, Command, EventData};
use regex::Regex;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

pub const RESOURCE_TYPE: &str = "policy";

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type")]
pub enum PolicyEvent {
    Created {
        policy_id: Uuid,
        project_id: Uuid,
        name: String,
        policy_type: String,
        config: serde_json::Value,
    },
    ConfigUpdated {
        policy_type: String,
        config: serde_json::Value,
    },
    EnabledToggled {
        enabled: bool,
    },
    Deleted,
}

impl EventData for PolicyEvent {
    fn event_type(&self) -> &'static str {
        match self {
            PolicyEvent::Created { .. } => "policy.created",
            PolicyEvent::ConfigUpdated { .. } => "policy.config_updated",
            PolicyEvent::EnabledToggled { .. } => "policy.enabled_toggled",
            PolicyEvent::Deleted => "policy.deleted",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PolicyStatus {
    NonExistent,
    Active,
    Deleted,
}

#[derive(Debug)]
pub struct PolicyAggregate {
    pub status: PolicyStatus,
    pub policy_id: Option<Uuid>,
    pub project_id: Option<Uuid>,
    pub name: String,
    pub enabled: bool,
    pub policy_type: String,
    pub config: serde_json::Value,
}

impl Default for PolicyAggregate {
    fn default() -> Self {
        Self {
            status: PolicyStatus::NonExistent,
            policy_id: None,
            project_id: None,
            name: String::new(),
            enabled: true,
            policy_type: String::new(),
            config: serde_json::Value::Null,
        }
    }
}

impl Aggregate for PolicyAggregate {
    type Event = PolicyEvent;

    fn stream_category() -> &'static str {
        RESOURCE_TYPE
    }

    fn apply(&mut self, event: &PolicyEvent) {
        match event {
            PolicyEvent::Created {
                policy_id,
                project_id,
                name,
                policy_type,
                config,
            } => {
                self.status = PolicyStatus::Active;
                self.policy_id = Some(*policy_id);
                self.project_id = Some(*project_id);
                self.name.clone_from(name);
                self.enabled = true;
                self.policy_type.clone_from(policy_type);
                self.config.clone_from(config);
            }
            PolicyEvent::ConfigUpdated {
                policy_type,
                config,
            } => {
                self.policy_type.clone_from(policy_type);
                self.config.clone_from(config);
            }
            PolicyEvent::EnabledToggled { enabled } => {
                self.enabled = *enabled;
            }
            PolicyEvent::Deleted => {
                self.status = PolicyStatus::Deleted;
            }
        }
    }
}

pub fn validate_policy_config(policy_type: &str, config: &serde_json::Value) -> anyhow::Result<()> {
    match policy_type {
        "soak_time" => {
            let source = config
                .get("source_environment")
                .and_then(|v| v.as_str())
                .unwrap_or("");
            let target = config
                .get("target_environment")
                .and_then(|v| v.as_str())
                .unwrap_or("");
            let duration = config
                .get("duration_seconds")
                .and_then(|v| v.as_i64())
                .unwrap_or(0);
            if source.is_empty() {
                bail!("source_environment is required for soak_time policy");
            }
            if target.is_empty() {
                bail!("target_environment is required for soak_time policy");
            }
            if duration <= 0 {
                bail!("duration_seconds must be positive for soak_time policy");
            }
        }
        "branch_restriction" => {
            let target = config
                .get("target_environment")
                .and_then(|v| v.as_str())
                .unwrap_or("");
            let pattern = config
                .get("branch_pattern")
                .and_then(|v| v.as_str())
                .unwrap_or("");
            if target.is_empty() {
                bail!("target_environment is required for branch_restriction policy");
            }
            if pattern.is_empty() {
                bail!("branch_pattern is required for branch_restriction policy");
            }
            Regex::new(pattern)
                .map_err(|e| anyhow::anyhow!("invalid regex for branch_pattern: {e}"))?;
        }
        "supersede_pending" => {
            let target = config
                .get("target_environment")
                .and_then(|v| v.as_str())
                .unwrap_or("");
            if target.is_empty() {
                bail!("target_environment is required for supersede_pending policy");
            }
            if config
                .get("cancel_in_progress")
                .and_then(|v| v.as_bool())
                .unwrap_or(false)
            {
                bail!(
                    "cancel_in_progress is not implemented: the policy lets a running deploy \
                     finish and collapses the queue behind it — see design/SKIP-TO-LATEST.md \
                     section 3"
                );
            }
        }
        "approval" => {
            let target = config
                .get("target_environment")
                .and_then(|v| v.as_str())
                .unwrap_or("");
            let required = config
                .get("required_approvals")
                .and_then(|v| v.as_i64())
                .unwrap_or(0);
            if target.is_empty() {
                bail!("target_environment is required for approval policy");
            }
            if required < 1 {
                bail!("required_approvals must be >= 1 for approval policy");
            }
            let approvers: Vec<String> = match config.get("approvers") {
                None | Some(serde_json::Value::Null) => Vec::new(),
                Some(v) => serde_json::from_value(v.clone())
                    .map_err(|e| anyhow::anyhow!("approvers must be a list of names: {e}"))?,
            };
            crate::approvers::validate("approval policy", &approvers)?;
        }
        other => bail!("unknown policy type: {other}"),
    }
    Ok(())
}

pub struct CreatePolicyParams {
    pub policy_id: Uuid,
    pub project_id: Uuid,
    pub name: String,
    pub policy_type: String,
    pub config: serde_json::Value,
}

pub struct UpdatePolicyConfigParams {
    pub policy_type: String,
    pub config: serde_json::Value,
}

pub enum PolicyCommand {
    Create {
        params: CreatePolicyParams,
        enabled: bool,
    },
    Update {
        enabled: Option<bool>,
        config: Option<UpdatePolicyConfigParams>,
    },
    Delete,
}

impl Command for PolicyCommand {
    type Aggregate = PolicyAggregate;
    type Error = anyhow::Error;
    type Events = Vec<PolicyEvent>;

    fn handle(self, state: &PolicyAggregate) -> anyhow::Result<Self::Events> {
        match self {
            Self::Create { params, enabled } => {
                if state.status == PolicyStatus::Active {
                    bail!("policy '{}' already exists", params.name);
                }

                validate_policy_config(&params.policy_type, &params.config)?;
                let created = PolicyEvent::Created {
                    policy_id: params.policy_id,
                    project_id: params.project_id,
                    name: params.name,
                    policy_type: params.policy_type,
                    config: params.config,
                };
                if enabled {
                    Ok(vec![created])
                } else {
                    Ok(vec![created, PolicyEvent::EnabledToggled { enabled }])
                }
            }
            Self::Update { enabled, config } => {
                let enabled = enabled.filter(|&enabled| enabled != state.enabled);
                if enabled.is_none() && config.is_none() {
                    return Ok(Vec::new());
                }
                match state.status {
                    PolicyStatus::NonExistent => bail!("policy does not exist"),
                    PolicyStatus::Deleted => bail!("policy has been deleted"),
                    PolicyStatus::Active => {}
                }

                if let Some(config) = &config {
                    validate_policy_config(&config.policy_type, &config.config)?;
                }
                Ok(enabled
                    .map(|enabled| PolicyEvent::EnabledToggled { enabled })
                    .into_iter()
                    .chain(config.map(|config| PolicyEvent::ConfigUpdated {
                        policy_type: config.policy_type,
                        config: config.config,
                    }))
                    .collect())
            }
            Self::Delete => match state.status {
                PolicyStatus::NonExistent => bail!("policy does not exist"),
                PolicyStatus::Deleted => bail!("policy is already deleted"),
                PolicyStatus::Active => Ok(vec![PolicyEvent::Deleted]),
            },
        }
    }
}

pub fn stream_key(project_id: &Uuid, name: &str) -> String {
    format!("{project_id}/{name}")
}

#[cfg(test)]
mod tests {
    use super::*;
    use mire::AggregateRoot;

    fn new_root() -> AggregateRoot<PolicyAggregate> {
        AggregateRoot::new("proj123/my-policy")
    }

    fn soak_time_config() -> serde_json::Value {
        serde_json::json!({
            "source_environment": "staging",
            "target_environment": "production",
            "duration_seconds": 3600
        })
    }

    fn branch_config() -> serde_json::Value {
        serde_json::json!({
            "target_environment": "production",
            "branch_pattern": "^main$"
        })
    }

    fn approval_config() -> serde_json::Value {
        serde_json::json!({
            "target_environment": "production",
            "required_approvals": 2
        })
    }

    fn default_params() -> CreatePolicyParams {
        CreatePolicyParams {
            policy_id: Uuid::from_u128(1),
            project_id: Uuid::from_u128(2),
            name: "my-policy".into(),
            policy_type: "soak_time".into(),
            config: soak_time_config(),
        }
    }

    fn record(
        root: &mut AggregateRoot<PolicyAggregate>,
        command: PolicyCommand,
    ) -> anyhow::Result<()> {
        let events = command.handle(&root.state)?;
        root.record_many(events);
        Ok(())
    }

    fn create(
        root: &mut AggregateRoot<PolicyAggregate>,
        params: CreatePolicyParams,
    ) -> anyhow::Result<()> {
        record(
            root,
            PolicyCommand::Create {
                params,
                enabled: true,
            },
        )
    }

    #[test]
    fn create_policy_records_event() {
        let mut root = new_root();
        let params = default_params();
        let id = params.policy_id;
        create(&mut root, params).unwrap();

        assert_eq!(root.state.status, PolicyStatus::Active);
        assert_eq!(root.state.policy_id, Some(id));
        assert_eq!(root.state.name, "my-policy");
        assert_eq!(root.state.policy_type, "soak_time");
        assert!(root.state.enabled);
        assert_eq!(root.pending_count(), 1);
    }

    #[test]
    fn create_all_policy_types() {
        for (pt, cfg) in [
            ("soak_time", soak_time_config()),
            ("branch_restriction", branch_config()),
            ("approval", approval_config()),
        ] {
            let mut root = AggregateRoot::new(&format!("x/{pt}"));
            let params = CreatePolicyParams {
                name: pt.into(),
                policy_type: pt.into(),
                config: cfg,
                ..default_params()
            };
            assert!(create(&mut root, params).is_ok());
        }
    }

    #[test]
    fn create_rejects_if_already_exists() {
        let mut root = new_root();
        create(&mut root, default_params()).unwrap();
        let err = create(&mut root, default_params());
        assert!(err.unwrap_err().to_string().contains("already exists"));
    }

    #[test]
    fn create_rejects_invalid_soak_time() {
        let mut root = new_root();
        let params = CreatePolicyParams {
            config: serde_json::json!({"source_environment": "", "target_environment": "prod", "duration_seconds": 100}),
            ..default_params()
        };
        assert!(create(&mut root, params).is_err());
    }

    #[test]
    fn create_rejects_invalid_branch_pattern() {
        let mut root = new_root();
        let params = CreatePolicyParams {
            policy_type: "branch_restriction".into(),
            config: serde_json::json!({"target_environment": "prod", "branch_pattern": "[invalid"}),
            ..default_params()
        };
        assert!(create(&mut root, params).is_err());
    }

    #[test]
    fn create_rejects_unknown_type() {
        let mut root = new_root();
        let params = CreatePolicyParams {
            policy_type: "unknown".into(),
            config: serde_json::json!({}),
            ..default_params()
        };
        assert!(create(&mut root, params).is_err());
    }

    fn branch_update(enabled: Option<bool>) -> PolicyCommand {
        PolicyCommand::Update {
            enabled,
            config: Some(UpdatePolicyConfigParams {
                policy_type: "branch_restriction".into(),
                config: branch_config(),
            }),
        }
    }

    #[test]
    fn update_config_changes_type_and_config() {
        let mut root = new_root();
        create(&mut root, default_params()).unwrap();

        record(&mut root, branch_update(None)).unwrap();

        assert_eq!(root.state.policy_type, "branch_restriction");
        assert_eq!(root.state.config, branch_config());
        assert_eq!(root.pending_count(), 2);
    }

    #[test]
    fn updating_to_the_current_enabled_value_records_nothing() {
        let mut root = new_root();
        create(&mut root, default_params()).unwrap();
        root.take_pending();

        record(
            &mut root,
            PolicyCommand::Update {
                enabled: Some(true),
                config: None,
            },
        )
        .unwrap();

        assert_eq!(root.pending_count(), 0);
    }

    #[test]
    fn update_config_rejects_non_existent() {
        let mut root = new_root();
        let err = record(&mut root, branch_update(None));
        assert!(err.unwrap_err().to_string().contains("does not exist"));
    }

    #[test]
    fn a_disabled_policy_starts_disabled_and_can_be_enabled() {
        let mut root = new_root();
        record(
            &mut root,
            PolicyCommand::Create {
                params: default_params(),
                enabled: false,
            },
        )
        .unwrap();
        assert!(!root.state.enabled);

        record(
            &mut root,
            PolicyCommand::Update {
                enabled: Some(true),
                config: None,
            },
        )
        .unwrap();
        assert!(root.state.enabled);
    }

    #[test]
    fn delete_transitions_to_deleted() {
        let mut root = new_root();
        create(&mut root, default_params()).unwrap();
        record(&mut root, PolicyCommand::Delete).unwrap();
        assert_eq!(root.state.status, PolicyStatus::Deleted);
    }

    #[test]
    fn create_after_delete_starts_a_new_policy() {
        let mut root = new_root();
        let first = default_params();
        let second = CreatePolicyParams {
            policy_id: Uuid::from_u128(3),
            ..default_params()
        };
        let second_id = second.policy_id;
        create(&mut root, first).unwrap();
        record(&mut root, PolicyCommand::Delete).unwrap();

        create(&mut root, second).unwrap();
        assert_eq!(root.state.policy_id, Some(second_id));
        assert_eq!(root.state.status, PolicyStatus::Active);
    }

    #[test]
    fn delete_rejects_non_existent() {
        let mut root = new_root();
        assert!(record(&mut root, PolicyCommand::Delete).is_err());
    }

    #[test]
    fn delete_rejects_already_deleted() {
        let mut root = new_root();
        create(&mut root, default_params()).unwrap();
        record(&mut root, PolicyCommand::Delete).unwrap();
        assert!(
            record(&mut root, PolicyCommand::Delete)
                .unwrap_err()
                .to_string()
                .contains("already deleted")
        );
    }

    #[test]
    fn hydrate_full_lifecycle() {
        let mut root = new_root();
        create(&mut root, default_params()).unwrap();
        record(&mut root, branch_update(Some(false))).unwrap();
        record(&mut root, PolicyCommand::Delete).unwrap();

        let events: Vec<_> = root
            .take_pending()
            .into_iter()
            .enumerate()
            .map(|(i, e)| mire::RecordedEvent {
                global_position: i as i64 + 1,
                stream_id: "policy-proj123/my-policy".into(),
                stream_version: i as i64 + 1,
                event_type: e.event_type().into(),
                data: serde_json::to_value(&e).unwrap(),
                metadata: serde_json::json!({}),
                transaction_id: (i as i64 + 1) as u64,
                created_at: chrono::DateTime::UNIX_EPOCH,
            })
            .collect();

        assert_eq!(events.len(), 4);

        let replayed = AggregateRoot::<PolicyAggregate>::hydrate(
            "policy-proj123/my-policy".into(),
            &events,
            events.len() as i64,
        )
        .expect("valid contiguous event history");

        assert_eq!(replayed.state.status, PolicyStatus::Deleted);
        assert!(!replayed.state.enabled);
        assert_eq!(replayed.state.policy_type, "branch_restriction");
    }

    #[test]
    fn event_serde_roundtrip() {
        let events = vec![
            PolicyEvent::Created {
                policy_id: Uuid::from_u128(1),
                project_id: Uuid::from_u128(2),
                name: "test".into(),
                policy_type: "soak_time".into(),
                config: soak_time_config(),
            },
            PolicyEvent::ConfigUpdated {
                policy_type: "branch_restriction".into(),
                config: branch_config(),
            },
            PolicyEvent::EnabledToggled { enabled: false },
            PolicyEvent::Deleted,
        ];

        for event in &events {
            let json = serde_json::to_value(event).unwrap();
            let back: PolicyEvent = serde_json::from_value(json).unwrap();
            assert_eq!(event.event_type(), back.event_type());
        }
    }

    #[test]
    fn validate_soak_time_requires_positive_duration() {
        let cfg = serde_json::json!({"source_environment": "stg", "target_environment": "prod", "duration_seconds": 0});
        assert!(validate_policy_config("soak_time", &cfg).is_err());
    }

    #[test]
    fn validate_approval_requires_min_one() {
        let cfg = serde_json::json!({"target_environment": "prod", "required_approvals": 0});
        assert!(validate_policy_config("approval", &cfg).is_err());
    }

    #[test]
    fn an_approval_policy_accepts_distinct_approvers_and_refuses_a_duplicate() {
        let cfg = serde_json::json!({
            "target_environment": "prod",
            "required_approvals": 1,
            "approvers": ["kjuulh", "admins"]
        });
        validate_policy_config("approval", &cfg).expect("valid");

        let dup = serde_json::json!({
            "target_environment": "prod",
            "required_approvals": 1,
            "approvers": ["kjuulh", "kjuulh"]
        });
        assert!(validate_policy_config("approval", &dup).is_err());
    }
}
