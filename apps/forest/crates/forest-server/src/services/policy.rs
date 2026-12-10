use anyhow::Context;
use regex::Regex;
use serde::{Deserialize, Serialize};
use sqlx::PgPool;
use uuid::Uuid;

use crate::State;

#[derive(Clone)]
pub struct PolicyRegistry {
    db: PgPool,
}

pub struct PolicyRecord {
    pub id: Uuid,
    pub project_id: Uuid,
    pub name: String,
    pub enabled: bool,
    pub policy_type: String,
    pub config: serde_json::Value,
    pub created_at: chrono::DateTime<chrono::Utc>,
    pub updated_at: chrono::DateTime<chrono::Utc>,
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

#[derive(Debug, Clone)]
pub struct ApprovalStateInfo {
    pub required_approvals: i32,
    pub current_approvals: i32,
    pub decisions: Vec<ApprovalDecisionInfo>,
}

#[derive(Debug, Clone)]
pub struct ApprovalDecisionInfo {
    pub user_id: String,
    pub username: String,
    pub decision: String,
    pub decided_at: String,
    pub comment: Option<String>,
}

#[derive(Debug)]
pub struct PolicyEvaluation {
    pub policy_name: String,
    pub policy_type: PolicyType,
    pub passed: bool,
    pub reason: String,
    pub approval_state: Option<ApprovalStateInfo>,
}

pub struct CreatePolicyParams {
    pub project_id: Uuid,
    pub name: String,
    pub config: PolicyConfig,
}

pub struct UpdatePolicyParams {
    pub enabled: Option<bool>,
    pub config: Option<PolicyConfig>,
}

impl PolicyRegistry {
    pub async fn create(&self, params: CreatePolicyParams) -> anyhow::Result<PolicyRecord> {
        self.validate_config(&params.config)?;

        let policy_type = params.config.policy_type().as_str().to_string();
        let config_json = params.config.to_json()?;

        let rec = sqlx::query_as!(
            PolicyRecord,
            r#"INSERT INTO policies (project_id, name, policy_type, config)
            VALUES ($1, $2, $3, $4)
            RETURNING id, project_id, name, enabled, policy_type, config, created_at, updated_at"#,
            params.project_id,
            params.name,
            policy_type,
            config_json,
        )
        .fetch_one(&self.db)
        .await
        .context("create policy")?;

        Ok(rec)
    }

    pub async fn update(
        &self,
        project_id: &Uuid,
        name: &str,
        params: UpdatePolicyParams,
    ) -> anyhow::Result<PolicyRecord> {
        if let Some(ref config) = params.config {
            self.validate_config(config)?;
        }

        let (policy_type, config_json) = match params.config {
            Some(ref c) => (
                Some(c.policy_type().as_str().to_string()),
                Some(c.to_json()?),
            ),
            None => (None, None),
        };

        let rec = sqlx::query_as!(
            PolicyRecord,
            r#"UPDATE policies SET
                enabled = COALESCE($3, enabled),
                policy_type = COALESCE($4, policy_type),
                config = COALESCE($5, config),
                updated_at = now()
            WHERE project_id = $1 AND name = $2
            RETURNING id, project_id, name, enabled, policy_type, config, created_at, updated_at"#,
            project_id,
            name,
            params.enabled,
            policy_type,
            config_json,
        )
        .fetch_optional(&self.db)
        .await
        .context("update policy")?
        .context("policy not found")?;

        Ok(rec)
    }

    pub async fn delete(&self, project_id: &Uuid, name: &str) -> anyhow::Result<()> {
        let res = sqlx::query!(
            "DELETE FROM policies WHERE project_id = $1 AND name = $2",
            project_id,
            name,
        )
        .execute(&self.db)
        .await
        .context("delete policy")?;

        if res.rows_affected() != 1 {
            anyhow::bail!("policy not found");
        }

        Ok(())
    }

    pub async fn list(&self, project_id: &Uuid) -> anyhow::Result<Vec<PolicyRecord>> {
        let recs = sqlx::query_as!(
            PolicyRecord,
            r#"SELECT id, project_id, name, enabled, policy_type, config, created_at, updated_at
            FROM policies
            WHERE project_id = $1
            ORDER BY name"#,
            project_id,
        )
        .fetch_all(&self.db)
        .await
        .context("list policies")?;

        Ok(recs)
    }

    pub async fn evaluate_for_environment(
        &self,
        project_id: &Uuid,
        target_environment: &str,
        branch: Option<&str>,
        release_intent_id: Option<&Uuid>,
        artifact_id: Option<&Uuid>,
    ) -> anyhow::Result<Vec<PolicyEvaluation>> {
        let policies = sqlx::query_as!(
            PolicyRecord,
            r#"SELECT id, project_id, name, enabled, policy_type, config, created_at, updated_at
            FROM policies
            WHERE project_id = $1 AND enabled = true
            ORDER BY name"#,
            project_id,
        )
        .fetch_all(&self.db)
        .await
        .context("evaluate policies")?;

        let mut evaluations = Vec::new();

        for policy in policies {
            let config = PolicyConfig::from_record(&policy.policy_type, &policy.config)?;

            match config {
                PolicyConfig::SoakTime(ref c) => {
                    if c.target_environment != target_environment {
                        continue;
                    }
                    let eval = self
                        .check_soak_time(project_id, c, &policy.name, artifact_id)
                        .await?;
                    evaluations.push(eval);
                }
                PolicyConfig::BranchRestriction(ref c) => {
                    if c.target_environment != target_environment {
                        continue;
                    }
                    let eval = self.check_branch_restriction(c, branch, &policy.name);
                    evaluations.push(eval);
                }
                PolicyConfig::Approval(ref c) => {
                    if c.target_environment != target_environment {
                        continue;
                    }
                    let eval = self
                        .check_approval(&policy.id, c, &policy.name, release_intent_id)
                        .await?;
                    evaluations.push(eval);
                }
                PolicyConfig::SupersedePending(ref c) => {
                    if c.target_environment != target_environment {
                        continue;
                    }
                    evaluations.push(PolicyEvaluation {
                        policy_name: policy.name.clone(),
                        policy_type: PolicyType::SupersedePending,
                        passed: true,
                        reason: format!(
                            "supersede-pending is active for {}: older pending releases \
                             collapse to the newest for each destination",
                            c.target_environment,
                        ),
                        approval_state: None,
                    });
                }
            }
        }

        Ok(evaluations)
    }

    pub async fn supersede_pending_for_environment(
        &self,
        project_id: &Uuid,
        target_environment: &str,
    ) -> anyhow::Result<Option<(String, SupersedePendingConfig)>> {
        let policies = sqlx::query!(
            r#"SELECT name, config
               FROM policies
               WHERE project_id = $1 AND enabled = true AND policy_type = 'supersede_pending'
               ORDER BY name"#,
            project_id,
        )
        .fetch_all(&self.db)
        .await
        .context("load supersede_pending policies")?;

        for policy in policies {
            let config: SupersedePendingConfig = match serde_json::from_value(policy.config) {
                Ok(c) => c,
                Err(e) => {
                    tracing::warn!(
                        policy = %policy.name,
                        "skipping unparseable supersede_pending config: {e}"
                    );
                    continue;
                }
            };
            if config.target_environment == target_environment {
                return Ok(Some((policy.name, config)));
            }
        }

        Ok(None)
    }

    fn validate_config(&self, config: &PolicyConfig) -> anyhow::Result<()> {
        match config {
            PolicyConfig::SoakTime(c) => {
                if c.source_environment.is_empty() {
                    anyhow::bail!("source_environment is required for soak_time policy");
                }
                if c.target_environment.is_empty() {
                    anyhow::bail!("target_environment is required for soak_time policy");
                }
                if c.source_environment == c.target_environment {
                    anyhow::bail!("{}", self_soak_reason(&c.source_environment));
                }
                if c.duration_seconds <= 0 {
                    anyhow::bail!("duration_seconds must be positive for soak_time policy");
                }
            }
            PolicyConfig::BranchRestriction(c) => {
                if c.target_environment.is_empty() {
                    anyhow::bail!("target_environment is required for branch_restriction policy");
                }
                if c.branch_pattern.is_empty() {
                    anyhow::bail!("branch_pattern is required for branch_restriction policy");
                }
                Regex::new(&c.branch_pattern).context("invalid regex for branch_pattern")?;
            }
            PolicyConfig::Approval(c) => {
                if c.target_environment.is_empty() {
                    anyhow::bail!("target_environment is required for approval policy");
                }
                if c.required_approvals < 1 {
                    anyhow::bail!("required_approvals must be >= 1 for approval policy");
                }
                crate::services::approvers::validate("approval policy", &c.approvers)?;
            }
            PolicyConfig::SupersedePending(c) => {
                if c.target_environment.is_empty() {
                    anyhow::bail!("target_environment is required for supersede_pending policy");
                }
                if c.cancel_in_progress {
                    anyhow::bail!(
                        "cancel_in_progress is not implemented: forest cannot interrupt an \
                         in-flight deploy into a defined state (a cancelled terraform apply \
                         leaves infrastructure no plan describes). The policy lets a running \
                         deploy finish and collapses the queue behind it — see \
                         design/SKIP-TO-LATEST.md section 3"
                    );
                }
            }
        }
        Ok(())
    }

    pub async fn environments_of_destinations(
        &self,
        project_id: &Uuid,
        destination_names: &[String],
    ) -> anyhow::Result<Vec<String>> {
        if destination_names.is_empty() {
            return Ok(Vec::new());
        }
        let environments = sqlx::query_scalar!(
            r#"SELECT DISTINCT d.environment as "environment!"
            FROM destinations d
            JOIN projects p ON p.organisation = d.organisation
            WHERE p.id = $1 AND d.name = ANY($2)"#,
            project_id,
            destination_names,
        )
        .fetch_all(&self.db)
        .await
        .context("environments of destinations")?;
        Ok(environments)
    }

    async fn check_soak_time(
        &self,
        project_id: &Uuid,
        config: &SoakTimeConfig,
        policy_name: &str,
        artifact_id: Option<&Uuid>,
    ) -> anyhow::Result<PolicyEvaluation> {
        let mut conn = self.db.acquire().await.context("check soak time")?;
        let last_deploy = last_source_deploy(
            &mut conn,
            project_id,
            artifact_id,
            &config.source_environment,
        )
        .await?;
        let (passed, reason) = soak_verdict(
            last_deploy,
            chrono::Utc::now(),
            config,
            artifact_id.is_some(),
        );
        Ok(PolicyEvaluation {
            policy_name: policy_name.to_string(),
            policy_type: PolicyType::SoakTime,
            passed,
            reason,
            approval_state: None,
        })
    }

    fn check_branch_restriction(
        &self,
        config: &BranchRestrictionConfig,
        branch: Option<&str>,
        policy_name: &str,
    ) -> PolicyEvaluation {
        branch_restriction_verdict(config, branch, policy_name)
    }

    async fn check_approval(
        &self,
        _policy_id: &Uuid,
        config: &ApprovalConfig,
        policy_name: &str,
        release_intent_id: Option<&Uuid>,
    ) -> anyhow::Result<PolicyEvaluation> {
        let Some(intent_id) = release_intent_id else {
            return Ok(PolicyEvaluation {
                policy_name: policy_name.to_string(),
                policy_type: PolicyType::Approval,
                passed: false,
                reason: "approval required — no release intent context".to_string(),
                approval_state: Some(ApprovalStateInfo {
                    required_approvals: config.required_approvals,
                    current_approvals: 0,
                    decisions: vec![],
                }),
            });
        };

        let approved_count = sqlx::query_scalar!(
            r#"SELECT COUNT(*) as "count!" FROM approval_decisions
             WHERE release_intent_id = $1 AND target_environment = $2 AND decision = 'approved'"#,
            intent_id,
            config.target_environment,
        )
        .fetch_one(&self.db)
        .await
        .context("count approvals")?;

        let decisions = sqlx::query!(
            r#"SELECT user_id, username, decision, comment, created_at
             FROM approval_decisions
             WHERE release_intent_id = $1 AND target_environment = $2
             ORDER BY created_at"#,
            intent_id,
            config.target_environment,
        )
        .fetch_all(&self.db)
        .await
        .context("list approval decisions")?;

        let passed = approved_count >= config.required_approvals as i64;
        let reason = if passed {
            format!(
                "approval satisfied: {}/{}",
                approved_count, config.required_approvals
            )
        } else {
            format!(
                "awaiting approval: {}/{}",
                approved_count, config.required_approvals
            )
        };

        Ok(PolicyEvaluation {
            policy_name: policy_name.to_string(),
            policy_type: PolicyType::Approval,
            passed,
            reason,
            approval_state: Some(ApprovalStateInfo {
                required_approvals: config.required_approvals,
                current_approvals: approved_count as i32,
                decisions: decisions
                    .iter()
                    .map(|d| ApprovalDecisionInfo {
                        user_id: d.user_id.to_string(),
                        username: d.username.clone(),
                        decision: d.decision.clone(),
                        decided_at: d.created_at.to_rfc3339(),
                        comment: d.comment.clone(),
                    })
                    .collect(),
            }),
        })
    }

    pub async fn record_approval_decision(
        &self,
        release_intent_id: &Uuid,
        policy_id: &Uuid,
        target_environment: &str,
        user_id: &Uuid,
        username: &str,
        decision: &str,
        comment: Option<&str>,
    ) -> anyhow::Result<()> {
        sqlx::query!(
            r#"INSERT INTO approval_decisions (release_intent_id, policy_id, target_environment, user_id, username, decision, comment)
             VALUES ($1, $2, $3, $4, $5, $6, $7)
             ON CONFLICT (release_intent_id, target_environment, user_id)
             DO UPDATE SET decision = EXCLUDED.decision, comment = EXCLUDED.comment, created_at = now()"#,
            release_intent_id,
            policy_id,
            target_environment,
            user_id,
            username,
            decision,
            comment,
        )
        .execute(&self.db)
        .await
        .context("record approval decision")?;
        Ok(())
    }

    pub async fn get_intent_actor_id(
        &self,
        release_intent_id: &Uuid,
    ) -> anyhow::Result<Option<Uuid>> {
        let row = sqlx::query_scalar!(
            "SELECT actor_id FROM release_intents WHERE id = $1",
            release_intent_id,
        )
        .fetch_optional(&self.db)
        .await
        .context("get intent actor")?;
        Ok(row.flatten())
    }

    pub async fn find_approval_policy_for_environment(
        &self,
        project_id: &Uuid,
        target_environment: &str,
    ) -> anyhow::Result<Option<PolicyRecord>> {
        let rec = sqlx::query_as!(
            PolicyRecord,
            r#"SELECT id, project_id, name, enabled, policy_type, config, created_at, updated_at
            FROM policies
            WHERE project_id = $1 AND enabled = true AND policy_type = 'approval'
              AND config->>'target_environment' = $2
            LIMIT 1"#,
            project_id,
            target_environment,
        )
        .fetch_optional(&self.db)
        .await
        .context("find approval policy")?;
        Ok(rec)
    }

    pub async fn get_approval_state_info(
        &self,
        release_intent_id: &Uuid,
        target_environment: &str,
        required_approvals: i32,
    ) -> anyhow::Result<ApprovalStateInfo> {
        let rows = sqlx::query!(
            r#"SELECT user_id, username, decision, comment, created_at
             FROM approval_decisions
             WHERE release_intent_id = $1 AND target_environment = $2
             ORDER BY created_at"#,
            release_intent_id,
            target_environment,
        )
        .fetch_all(&self.db)
        .await
        .context("get approval decisions")?;

        let current_approvals = rows.iter().filter(|r| r.decision == "approved").count() as i32;
        Ok(ApprovalStateInfo {
            required_approvals,
            current_approvals,
            decisions: rows
                .into_iter()
                .map(|r| ApprovalDecisionInfo {
                    user_id: r.user_id.to_string(),
                    username: r.username,
                    decision: r.decision,
                    decided_at: r.created_at.to_rfc3339(),
                    comment: r.comment,
                })
                .collect(),
        })
    }
}

pub trait PolicyRegistryState {
    fn policy_registry(&self) -> PolicyRegistry;
}

impl PolicyRegistryState for State {
    fn policy_registry(&self) -> PolicyRegistry {
        PolicyRegistry {
            db: self.db.clone(),
        }
    }
}

pub async fn last_source_deploy(
    conn: &mut sqlx::PgConnection,
    project_id: &Uuid,
    artifact_id: Option<&Uuid>,
    source_environment: &str,
) -> anyhow::Result<Option<chrono::DateTime<chrono::Utc>>> {
    sqlx::query_scalar!(
        r#"SELECT MAX(rs.updated_at) as "max_updated_at"
        FROM release_states rs
        JOIN destinations d ON rs.destination_id = d.id
        WHERE rs.project_id = $1
          AND ($2::uuid IS NULL OR rs.artifact_id = $2)
          AND d.environment = $3
          AND rs.mode = 'deploy'
          AND rs.status = 'SUCCEEDED'"#,
        project_id,
        artifact_id,
        source_environment,
    )
    .fetch_one(conn)
    .await
    .context("find the last successful deploy to the soak source environment")
}

pub fn self_soak_reason(environment: &str) -> String {
    format!(
        "a soak_time policy whose source and target are both '{environment}' can never pass: \
         nothing deploys to {environment} until it has already deployed to {environment}. \
         Set the source to the environment before it, or disable the policy"
    )
}

pub fn soak_verdict(
    last_deploy: Option<chrono::DateTime<chrono::Utc>>,
    now: chrono::DateTime<chrono::Utc>,
    config: &SoakTimeConfig,
    for_artifact: bool,
) -> (bool, String) {
    if config.source_environment == config.target_environment {
        return (false, self_soak_reason(&config.target_environment));
    }
    let subject = if for_artifact {
        "this artifact"
    } else {
        "any artifact"
    };
    let Some(deployed_at) = last_deploy else {
        return (
            false,
            format!(
                "soak time not met: {subject} has no successful deploy to {} yet ({}s soak required before {})",
                config.source_environment, config.duration_seconds, config.target_environment,
            ),
        );
    };
    let elapsed = now - deployed_at;
    let required = chrono::Duration::seconds(config.duration_seconds);
    if elapsed >= required {
        (
            true,
            format!(
                "soak time satisfied: {}s since {subject} deployed to {} (required: {}s)",
                elapsed.num_seconds(),
                config.source_environment,
                config.duration_seconds,
            ),
        )
    } else {
        (
            false,
            format!(
                "soak time not met: {}s remaining ({}s since {subject} deployed to {}, {}s required)",
                (required - elapsed).num_seconds(),
                elapsed.num_seconds(),
                config.source_environment,
                config.duration_seconds,
            ),
        )
    }
}

pub fn branch_restriction_verdict(
    config: &BranchRestrictionConfig,
    branch: Option<&str>,
    policy_name: &str,
) -> PolicyEvaluation {
    match branch.filter(|branch| !branch.trim().is_empty()) {
        Some(b) => match Regex::new(&config.branch_pattern) {
            Ok(re) => {
                if re.is_match(b) {
                    PolicyEvaluation {
                        policy_name: policy_name.to_string(),
                        policy_type: PolicyType::BranchRestriction,
                        passed: true,
                        reason: format!(
                            "branch '{}' matches pattern '{}'",
                            b, config.branch_pattern
                        ),
                        approval_state: None,
                    }
                } else {
                    PolicyEvaluation {
                        policy_name: policy_name.to_string(),
                        policy_type: PolicyType::BranchRestriction,
                        passed: false,
                        reason: format!(
                            "branch '{}' does not match required pattern '{}' for {}",
                            b, config.branch_pattern, config.target_environment
                        ),
                        approval_state: None,
                    }
                }
            }
            Err(e) => {
                tracing::warn!(
                    pattern = config.branch_pattern,
                    "invalid regex in branch restriction policy: {e}"
                );
                PolicyEvaluation {
                    policy_name: policy_name.to_string(),
                    policy_type: PolicyType::BranchRestriction,
                    passed: false,
                    reason: format!("invalid branch pattern: {e}"),
                    approval_state: None,
                }
            }
        },
        None => PolicyEvaluation {
            policy_name: policy_name.to_string(),
            policy_type: PolicyType::BranchRestriction,
            passed: false,
            reason: format!(
                "branch metadata is absent or empty; required pattern '{}' for {}",
                config.branch_pattern, config.target_environment
            ),
            approval_state: None,
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_artifact_is_soaked_at_the_exact_elapsed_boundary() {
        let deployed_at = chrono::DateTime::from_timestamp(1_700_000_000, 0).unwrap();
        let config = SoakTimeConfig {
            source_environment: "dev".into(),
            target_environment: "prod".into(),
            duration_seconds: 60,
        };
        let boundary = deployed_at + chrono::Duration::seconds(60);
        assert!(
            !soak_verdict(
                Some(deployed_at),
                boundary - chrono::Duration::nanoseconds(1),
                &config,
                true,
            )
            .0
        );
        assert!(soak_verdict(Some(deployed_at), boundary, &config, true).0);
    }

    #[test]
    fn a_soak_policy_on_its_own_environment_says_it_can_never_pass() {
        let config = SoakTimeConfig {
            source_environment: "dev".into(),
            target_environment: "dev".into(),
            duration_seconds: 30,
        };
        let (passed, reason) =
            soak_verdict(Some(chrono::Utc::now()), chrono::Utc::now(), &config, true);
        assert!(!passed);
        assert!(reason.contains("can never pass"), "{reason}");
    }

    #[test]
    fn missing_branch_metadata_cannot_satisfy_even_a_permissive_restriction() {
        let config = BranchRestrictionConfig {
            target_environment: "prod".into(),
            branch_pattern: ".*".into(),
        };
        for branch in [None, Some(""), Some(" \t\n")] {
            assert!(!branch_restriction_verdict(&config, branch, "restricted").passed);
        }
        assert!(branch_restriction_verdict(&config, Some("feature/real"), "restricted").passed);
    }
}
