use anyhow::Context;
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SoakTimeConfig {
    pub source_environment: String,
    pub target_environment: String,
    pub duration_seconds: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BranchRestrictionConfig {
    pub target_environment: String,
    pub branch_pattern: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ApprovalConfig {
    pub target_environment: String,
    pub required_approvals: i32,
    /// Who is told about the wait; it never limits who may approve.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub approvers: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SupersedePendingConfig {
    pub target_environment: String,

    #[serde(default)]
    pub same_branch_only: bool,

    #[serde(default)]
    pub cancel_in_progress: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PolicyType {
    SoakTime,
    BranchRestriction,
    Approval,
    SupersedePending,
}

impl PolicyType {
    pub fn as_str(&self) -> &'static str {
        match self {
            PolicyType::SoakTime => "soak_time",
            PolicyType::BranchRestriction => "branch_restriction",
            PolicyType::Approval => "approval",
            PolicyType::SupersedePending => "supersede_pending",
        }
    }
}

impl std::str::FromStr for PolicyType {
    type Err = anyhow::Error;

    fn from_str(s: &str) -> anyhow::Result<Self> {
        match s {
            "soak_time" => Ok(PolicyType::SoakTime),
            "branch_restriction" => Ok(PolicyType::BranchRestriction),
            "approval" => Ok(PolicyType::Approval),
            "supersede_pending" => Ok(PolicyType::SupersedePending),
            other => anyhow::bail!("unknown policy type: {other}"),
        }
    }
}

#[derive(Debug, Clone)]
pub enum PolicyConfig {
    SoakTime(SoakTimeConfig),
    BranchRestriction(BranchRestrictionConfig),
    Approval(ApprovalConfig),
    SupersedePending(SupersedePendingConfig),
}

impl PolicyConfig {
    pub fn policy_type(&self) -> PolicyType {
        match self {
            PolicyConfig::SoakTime(_) => PolicyType::SoakTime,
            PolicyConfig::BranchRestriction(_) => PolicyType::BranchRestriction,
            PolicyConfig::Approval(_) => PolicyType::Approval,
            PolicyConfig::SupersedePending(_) => PolicyType::SupersedePending,
        }
    }

    pub fn to_json(&self) -> anyhow::Result<serde_json::Value> {
        match self {
            PolicyConfig::SoakTime(c) => {
                serde_json::to_value(c).context("serialize soak_time config")
            }
            PolicyConfig::BranchRestriction(c) => {
                serde_json::to_value(c).context("serialize branch_restriction config")
            }
            PolicyConfig::Approval(c) => {
                serde_json::to_value(c).context("serialize approval config")
            }
            PolicyConfig::SupersedePending(c) => {
                serde_json::to_value(c).context("serialize supersede_pending config")
            }
        }
    }

    pub fn from_record(policy_type: &str, config: &serde_json::Value) -> anyhow::Result<Self> {
        match policy_type {
            "soak_time" => {
                let c: SoakTimeConfig =
                    serde_json::from_value(config.clone()).context("parse soak_time config")?;
                Ok(PolicyConfig::SoakTime(c))
            }
            "branch_restriction" => {
                let c: BranchRestrictionConfig = serde_json::from_value(config.clone())
                    .context("parse branch_restriction config")?;
                Ok(PolicyConfig::BranchRestriction(c))
            }
            "approval" => {
                let c: ApprovalConfig =
                    serde_json::from_value(config.clone()).context("parse approval config")?;
                Ok(PolicyConfig::Approval(c))
            }
            "supersede_pending" => {
                let c: SupersedePendingConfig = serde_json::from_value(config.clone())
                    .context("parse supersede_pending config")?;
                Ok(PolicyConfig::SupersedePending(c))
            }
            other => anyhow::bail!("unknown policy type: {other}"),
        }
    }
}
