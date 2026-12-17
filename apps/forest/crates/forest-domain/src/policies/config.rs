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
