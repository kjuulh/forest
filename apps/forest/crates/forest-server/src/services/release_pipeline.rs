use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};

use anyhow::Context;
use serde::{Deserialize, Serialize};
use sqlx::PgPool;
use uuid::Uuid;

use crate::State;

pub type PipelineStages = HashMap<String, StageDefinition>;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StageDefinition {
    #[serde(default)]
    pub depends_on: Vec<String>,

    #[serde(flatten)]
    pub config: StageConfig,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum StageConfig {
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
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        approval_policies: Vec<String>,
        #[serde(default, skip_serializing_if = "ApprovalPolicyMode::is_shadow")]
        approval_policy_mode: ApprovalPolicyMode,
        /// Who is told about the wait; it never limits who may approve.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        approvers: Vec<String>,
    },
    Gate {
        requires: Vec<SignalRequirement>,
        timeout_seconds: i64,
        #[serde(default)]
        on_timeout: GateTimeout,
    },
    /// A decision point. In shadow mode, the only mode, it evaluates its
    /// policies, records the route it would take, and succeeds at once, so
    /// every stage after it runs as if it were not there.
    Policy {
        policies: Vec<String>,
        #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
        routes: BTreeMap<String, Vec<String>>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        default_route: Option<String>,
        #[serde(default, skip_serializing_if = "ApprovalPolicyMode::is_shadow")]
        mode: ApprovalPolicyMode,
    },
}

/// How a plan stage's approval policies act. Only shadow exists: they are
/// evaluated and recorded, and the stage parks or auto-approves as it would
/// without them. A mode this server does not know reads as shadow, the side
/// that never approves anything.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ApprovalPolicyMode {
    #[default]
    #[serde(other)]
    Shadow,
}

impl ApprovalPolicyMode {
    pub fn is_shadow(&self) -> bool {
        *self == Self::Shadow
    }

    /// The pipeline API's form: empty means shadow. `enforce` is refused until
    /// enforcement is signed off.
    pub fn parse(stage_id: &str, mode: &str) -> anyhow::Result<Self> {
        Self::parse_field(stage_id, "approval_policy_mode", mode)
    }

    pub fn parse_field(stage_id: &str, field: &str, mode: &str) -> anyhow::Result<Self> {
        match mode {
            "" | "shadow" => Ok(Self::Shadow),
            "enforce" => anyhow::bail!(
                "stage '{stage_id}': {field} 'enforce' is not available yet; \
                 policies run in shadow mode (recorded, never acted on) until \
                 enforcement is signed off"
            ),
            other => {
                anyhow::bail!("stage '{stage_id}': {field} '{other}' is not a mode; use 'shadow'")
            }
        }
    }

    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Shadow => "shadow",
        }
    }
}

pub const MAX_APPROVAL_POLICIES: usize = 16;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SignalRequirement {
    pub signal: String,

    #[serde(default, rename = "in")]
    pub accept: Vec<String>,
}

impl SignalRequirement {
    pub fn accepted(&self) -> Vec<String> {
        if self.accept.is_empty() {
            vec!["HEALTHY".to_string()]
        } else {
            self.accept.clone()
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GateTimeout {
    #[default]
    Fail,
    Proceed,
}

impl StageDefinition {
    pub fn deploy(environment: impl Into<String>, depends_on: Vec<String>) -> Self {
        Self {
            depends_on,
            config: StageConfig::Deploy {
                environment: environment.into(),
            },
        }
    }

    pub fn wait(duration_seconds: i64, depends_on: Vec<String>) -> Self {
        Self {
            depends_on,
            config: StageConfig::Wait { duration_seconds },
        }
    }

    pub fn plan(
        environment: impl Into<String>,
        auto_approve: bool,
        depends_on: Vec<String>,
    ) -> Self {
        Self {
            depends_on,
            config: StageConfig::Plan {
                environment: environment.into(),
                auto_approve,
                destroy: false,
                approval_policies: Vec::new(),
                approval_policy_mode: ApprovalPolicyMode::Shadow,
                approvers: Vec::new(),
            },
        }
    }

    pub fn destroy_plan(environment: impl Into<String>, depends_on: Vec<String>) -> Self {
        Self {
            depends_on,
            config: StageConfig::Plan {
                environment: environment.into(),
                auto_approve: false,
                destroy: true,
                approval_policies: Vec::new(),
                approval_policy_mode: ApprovalPolicyMode::Shadow,
                approvers: Vec::new(),
            },
        }
    }

    pub fn gate(
        requires: Vec<SignalRequirement>,
        timeout_seconds: i64,
        on_timeout: GateTimeout,
        depends_on: Vec<String>,
    ) -> Self {
        Self {
            depends_on,
            config: StageConfig::Gate {
                requires,
                timeout_seconds,
                on_timeout,
            },
        }
    }
}

pub type StageStates = HashMap<String, StageState>;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StageState {
    pub status: StageStatus,

    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub queued_at: Option<String>,

    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub started_at: Option<String>,

    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub completed_at: Option<String>,

    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error_message: Option<String>,

    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub release_ids: Option<Vec<String>>,

    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub wait_until: Option<String>,

    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub approval_status: Option<ApprovalStatus>,

    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub approval_at: Option<String>,

    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub approved_by: Option<String>,

    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub gate_deadline: Option<String>,

    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub gate_waiting_on: Option<Vec<String>>,

    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stale_by: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum ApprovalStatus {
    AwaitingApproval,
    Approved,
    Rejected,
}

impl ApprovalStatus {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::AwaitingApproval => "AWAITING_APPROVAL",
            Self::Approved => "APPROVED",
            Self::Rejected => "REJECTED",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum StageStatus {
    Pending,
    Active,
    Succeeded,
    Failed,
    Cancelled,
    Superseded,
    /// Reserved for enforced policy routing: a stage on a route not taken.
    /// This server never sets it, but reads it and treats it as finished, so
    /// a stage status a later routing server writes does not stop this one.
    /// It does not make a rollback safe on its own: a server older than this
    /// one cannot read a policy stage at all.
    Skipped,
}

impl StageState {
    pub fn pending() -> Self {
        Self {
            status: StageStatus::Pending,
            queued_at: None,
            started_at: None,
            completed_at: None,
            error_message: None,
            release_ids: None,
            wait_until: None,
            approval_status: None,
            approval_at: None,
            approved_by: None,
            gate_deadline: None,
            gate_waiting_on: None,
            stale_by: None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StageType {
    Deploy,
    Wait,
    Plan,
    Gate,
    Policy,
}

impl StageType {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Deploy => "deploy",
            Self::Wait => "wait",
            Self::Plan => "plan",
            Self::Gate => "gate",
            Self::Policy => "policy",
        }
    }
}

impl std::fmt::Display for StageType {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

impl StageConfig {
    pub fn stage_type(&self) -> StageType {
        match self {
            Self::Deploy { .. } => StageType::Deploy,
            Self::Wait { .. } => StageType::Wait,
            Self::Plan { .. } => StageType::Plan,
            Self::Gate { .. } => StageType::Gate,
            Self::Policy { .. } => StageType::Policy,
        }
    }
}

fn validate_approval_policies(id: &str, names: &[String]) -> anyhow::Result<()> {
    validate_policy_names(id, "approval policy", "approval policies", names)
}

fn validate_policy_names(id: &str, one: &str, many: &str, names: &[String]) -> anyhow::Result<()> {
    if names.len() > MAX_APPROVAL_POLICIES {
        anyhow::bail!(
            "stage '{id}' names {} {many}; the limit is {MAX_APPROVAL_POLICIES}",
            names.len()
        );
    }
    let mut seen = HashSet::new();
    for name in names {
        if !crate::domains::policy_script::is_valid_name(name) {
            anyhow::bail!(
                "stage '{id}' names {one} '{name}', which is not a policy name: \
                 1-63 characters of a-z, 0-9 and '-', starting with a letter or digit"
            );
        }
        if !seen.insert(name.as_str()) {
            anyhow::bail!("stage '{id}' names {one} '{name}' twice");
        }
    }
    Ok(())
}

fn is_valid_route_name(name: &str) -> bool {
    !name.is_empty()
        && name
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
}

/// What makes "a script never invents a destination" structural: a route can
/// only name stages that wait on this stage, and every such stage is on
/// exactly one route, so enforcing later changes no pipeline's meaning.
fn validate_policy_stage(
    id: &str,
    policies: &[String],
    routes: &BTreeMap<String, Vec<String>>,
    default_route: Option<&str>,
    stages: &PipelineStages,
) -> anyhow::Result<()> {
    if policies.is_empty() {
        anyhow::bail!("policy stage '{id}' names no policies");
    }
    validate_policy_names(id, "policy", "policies", policies)?;

    let mut route_of: HashMap<&str, &str> = HashMap::new();
    for (route, targets) in routes {
        if !is_valid_route_name(route) {
            anyhow::bail!(
                "policy stage '{id}' has route '{route}', which is not a route name: \
                 a-z, 0-9 and '-' only"
            );
        }
        if targets.is_empty() {
            anyhow::bail!("policy stage '{id}': route '{route}' lists no stages");
        }
        for target in targets {
            let Some(def) = stages.get(target) else {
                anyhow::bail!(
                    "policy stage '{id}': route '{route}' lists '{target}', which does not exist"
                );
            };
            if !def.depends_on.iter().any(|d| d == id) {
                anyhow::bail!(
                    "policy stage '{id}': route '{route}' lists '{target}', which does not \
                     depend on '{id}'"
                );
            }
            if let Some(other) = route_of.insert(target.as_str(), route.as_str()) {
                anyhow::bail!(
                    "policy stage '{id}': stage '{target}' is on route '{other}' and route \
                     '{route}'; a stage is on exactly one route"
                );
            }
        }
    }

    if routes.is_empty() {
        if let Some(default_route) = default_route {
            anyhow::bail!(
                "policy stage '{id}' has default_route '{default_route}' but declares no routes"
            );
        }
        return Ok(());
    }
    match default_route {
        None => anyhow::bail!(
            "policy stage '{id}' declares routes, so it needs a default_route: the route an \
             approve takes"
        ),
        Some(default_route) if !routes.contains_key(default_route) => anyhow::bail!(
            "policy stage '{id}': default_route '{default_route}' is not one of its routes ({})",
            routes
                .keys()
                .map(String::as_str)
                .collect::<Vec<_>>()
                .join(", ")
        ),
        Some(_) => {}
    }

    let mut unrouted: Vec<&str> = stages
        .iter()
        .filter(|(other, def)| {
            def.depends_on.iter().any(|d| d == id) && !route_of.contains_key(other.as_str())
        })
        .map(|(other, _)| other.as_str())
        .collect();
    unrouted.sort_unstable();
    if let Some(first) = unrouted.first() {
        anyhow::bail!(
            "policy stage '{id}' declares routes, but '{first}' depends on it without being on \
             one; put every stage that depends on '{id}' on exactly one route"
        );
    }
    Ok(())
}

pub fn validate_pipeline(stages: &PipelineStages) -> anyhow::Result<()> {
    if stages.is_empty() {
        anyhow::bail!("pipeline must have at least one stage");
    }

    let ids: HashSet<&str> = stages.keys().map(|s| s.as_str()).collect();

    for (id, def) in stages {
        if let StageConfig::Deploy { environment } | StageConfig::Plan { environment, .. } =
            &def.config
            && environment.trim().is_empty()
        {
            anyhow::bail!(
                "{} stage '{id}' has no environment",
                def.config.stage_type()
            );
        }
        if let StageConfig::Plan {
            destroy: true,
            auto_approve: true,
            ..
        } = &def.config
        {
            anyhow::bail!(
                "stage '{id}' is a destroy plan with auto_approve — a destroy must be approved by a person"
            );
        }
        if let StageConfig::Plan {
            approval_policies,
            approvers,
            ..
        } = &def.config
        {
            validate_approval_policies(id, approval_policies)?;
            crate::services::approvers::validate(&format!("stage '{id}'"), approvers)?;
        }
    }

    for (id, def) in stages {
        if let StageConfig::Policy {
            policies,
            routes,
            default_route,
            ..
        } = &def.config
        {
            validate_policy_stage(id, policies, routes, default_route.as_deref(), stages)?;
        }
    }

    for (id, def) in stages {
        if let StageConfig::Gate {
            requires,
            timeout_seconds,
            ..
        } = &def.config
        {
            if requires.is_empty() {
                anyhow::bail!(
                    "gate stage '{id}' requires no signals, so it would open the moment it \
                     is reached — give it a requirement or use a wait stage"
                );
            }
            if *timeout_seconds <= 0 {
                anyhow::bail!(
                    "gate stage '{id}' has timeout_seconds {timeout_seconds}; a gate that \
                     never times out blocks the pipeline with nothing reporting why"
                );
            }
            for req in requires {
                if req.signal.trim().is_empty() {
                    anyhow::bail!("gate stage '{id}' has a requirement with no signal name");
                }
                for status in req.accepted() {
                    if !crate::services::release_signals::is_valid_status(&status) {
                        anyhow::bail!(
                            "gate stage '{id}' waits for signal '{}' to be '{status}', which \
                             is not a status any reporter can send — expected one of {:?}",
                            req.signal,
                            crate::services::release_signals::VALID_STATUSES,
                        );
                    }
                }
            }
        }

        for dep in &def.depends_on {
            if !ids.contains(dep.as_str()) {
                anyhow::bail!("stage '{id}' depends on '{dep}' which does not exist");
            }
            if dep == id {
                anyhow::bail!("stage '{id}' depends on itself");
            }
        }
    }

    let mut in_degree: HashMap<&str, usize> = HashMap::new();
    let mut adj: HashMap<&str, Vec<&str>> = HashMap::new();

    for (id, def) in stages {
        in_degree.entry(id.as_str()).or_insert(0);
        for dep in &def.depends_on {
            adj.entry(dep.as_str()).or_default().push(id.as_str());
            *in_degree.entry(id.as_str()).or_insert(0) += 1;
        }
    }

    let mut queue: VecDeque<&str> = in_degree
        .iter()
        .filter(|(_, d)| **d == 0)
        .map(|(&id, _)| id)
        .collect();

    let mut visited = 0;
    while let Some(node) = queue.pop_front() {
        visited += 1;
        if let Some(neighbors) = adj.get(node) {
            for &n in neighbors {
                let d = in_degree.get_mut(n).unwrap();
                *d -= 1;
                if *d == 0 {
                    queue.push_back(n);
                }
            }
        }
    }

    if visited != stages.len() {
        anyhow::bail!("pipeline contains a cycle");
    }

    Ok(())
}

pub fn find_ready_stages(stages: &PipelineStages, states: &StageStates) -> Vec<String> {
    let mut ready = Vec::new();
    for (id, def) in stages {
        let state = states.get(id);
        let is_pending = state.is_none_or(|s| s.status == StageStatus::Pending);
        if !is_pending {
            continue;
        }

        let all_deps_succeeded = def.depends_on.iter().all(|dep| {
            states
                .get(dep)
                .is_some_and(|s| s.status == StageStatus::Succeeded)
        });

        if all_deps_succeeded {
            ready.push(id.clone());
        }
    }
    ready
}

pub fn has_failed_dependency(
    stage_id: &str,
    stages: &PipelineStages,
    states: &StageStates,
) -> bool {
    let Some(def) = stages.get(stage_id) else {
        return false;
    };
    def.depends_on.iter().any(|dep| {
        states
            .get(dep)
            .is_some_and(|s| matches!(s.status, StageStatus::Failed | StageStatus::Cancelled))
    })
}

pub fn has_superseded_dependency(
    stage_id: &str,
    stages: &PipelineStages,
    states: &StageStates,
) -> bool {
    let Some(def) = stages.get(stage_id) else {
        return false;
    };
    def.depends_on.iter().any(|dep| {
        states
            .get(dep)
            .is_some_and(|s| s.status == StageStatus::Superseded)
    })
}

/// Today's "all" join: a stage after a skipped one is skipped too.
pub fn has_skipped_dependency(
    stage_id: &str,
    stages: &PipelineStages,
    states: &StageStates,
) -> bool {
    let Some(def) = stages.get(stage_id) else {
        return false;
    };
    def.depends_on.iter().any(|dep| {
        states
            .get(dep)
            .is_some_and(|s| s.status == StageStatus::Skipped)
    })
}

pub fn is_pipeline_complete(states: &StageStates) -> bool {
    states.values().all(|s| {
        matches!(
            s.status,
            StageStatus::Succeeded
                | StageStatus::Failed
                | StageStatus::Cancelled
                | StageStatus::Superseded
                | StageStatus::Skipped
        )
    })
}

pub fn init_stage_states(stages: &PipelineStages) -> StageStates {
    stages
        .keys()
        .map(|id| (id.clone(), StageState::pending()))
        .collect()
}

pub struct PipelineRecord {
    pub id: Uuid,
    pub project_id: Uuid,
    pub name: String,
    pub stages: serde_json::Value,
    pub enabled: bool,
    pub created_at: chrono::DateTime<chrono::Utc>,
    pub updated_at: chrono::DateTime<chrono::Utc>,
}

impl PipelineRecord {
    pub fn parse_stages(&self) -> anyhow::Result<PipelineStages> {
        serde_json::from_value(self.stages.clone()).context("parse pipeline stages from DB")
    }
}

pub struct CreatePipelineParams {
    pub project_id: Uuid,
    pub name: String,
    pub stages: PipelineStages,
}

pub struct UpdatePipelineParams {
    pub enabled: Option<bool>,
    pub stages: Option<PipelineStages>,
}

/// Persist the exact approval candidate once, only for a plan execution.
/// A retry or a deploy cannot replace what the reviewer already saw.
pub async fn seal_plan_output(db: &PgPool, release_id: Uuid, output: &str) -> anyhow::Result<bool> {
    let saved = sqlx::query(
        "UPDATE release_states SET plan_output = $2 \
         WHERE release_id = $1 AND mode = 'plan' AND plan_output IS NULL",
    )
    .bind(release_id)
    .bind(output)
    .execute(db)
    .await?;
    Ok(saved.rows_affected() == 1)
}

#[derive(Clone)]
pub struct ReleasePipelineRegistry {
    db: PgPool,
}

impl ReleasePipelineRegistry {
    pub async fn create(&self, params: CreatePipelineParams) -> anyhow::Result<PipelineRecord> {
        validate_pipeline(&params.stages)?;

        let stages_json = serde_json::to_value(&params.stages)?;

        let rec = sqlx::query_as!(
            PipelineRecord,
            r#"INSERT INTO release_pipelines (project_id, name, stages)
            VALUES ($1, $2, $3)
            RETURNING id, project_id, name, stages, enabled, created_at, updated_at"#,
            params.project_id,
            params.name,
            stages_json,
        )
        .fetch_one(&self.db)
        .await
        .context("create release pipeline")?;

        Ok(rec)
    }

    pub async fn update(
        &self,
        project_id: &Uuid,
        name: &str,
        params: UpdatePipelineParams,
    ) -> anyhow::Result<PipelineRecord> {
        let stages_json = if let Some(ref stages) = params.stages {
            validate_pipeline(stages)?;
            Some(serde_json::to_value(stages)?)
        } else {
            None
        };

        let rec = sqlx::query_as!(
            PipelineRecord,
            r#"UPDATE release_pipelines SET
                enabled = COALESCE($3, enabled),
                stages = COALESCE($4, stages),
                updated_at = now()
            WHERE project_id = $1 AND name = $2
            RETURNING id, project_id, name, stages, enabled, created_at, updated_at"#,
            project_id,
            name,
            params.enabled,
            stages_json,
        )
        .fetch_optional(&self.db)
        .await
        .context("update release pipeline")?
        .context("release pipeline not found")?;

        Ok(rec)
    }

    pub async fn delete(&self, project_id: &Uuid, name: &str) -> anyhow::Result<()> {
        let res = sqlx::query!(
            "DELETE FROM release_pipelines WHERE project_id = $1 AND name = $2",
            project_id,
            name,
        )
        .execute(&self.db)
        .await
        .context("delete release pipeline")?;

        if res.rows_affected() != 1 {
            anyhow::bail!("release pipeline not found");
        }

        Ok(())
    }

    pub async fn list(&self, project_id: &Uuid) -> anyhow::Result<Vec<PipelineRecord>> {
        let recs = sqlx::query_as!(
            PipelineRecord,
            r#"SELECT id, project_id, name, stages, enabled, created_at, updated_at
            FROM release_pipelines
            WHERE project_id = $1
            ORDER BY name"#,
            project_id,
        )
        .fetch_all(&self.db)
        .await
        .context("list release pipelines")?;

        Ok(recs)
    }

    pub async fn get_by_name(
        &self,
        project_id: &Uuid,
        name: &str,
    ) -> anyhow::Result<Option<PipelineRecord>> {
        let rec = sqlx::query_as!(
            PipelineRecord,
            r#"SELECT id, project_id, name, stages, enabled, created_at, updated_at
            FROM release_pipelines
            WHERE project_id = $1 AND name = $2"#,
            project_id,
            name,
        )
        .fetch_optional(&self.db)
        .await
        .context("get release pipeline")?;

        Ok(rec)
    }

    pub async fn get_enabled_for_project(
        &self,
        project_id: &Uuid,
    ) -> anyhow::Result<Option<PipelineRecord>> {
        let rec = sqlx::query_as!(
            PipelineRecord,
            r#"SELECT id, project_id, name, stages, enabled, created_at, updated_at
            FROM release_pipelines
            WHERE project_id = $1 AND enabled = true
            ORDER BY name
            LIMIT 1"#,
            project_id,
        )
        .fetch_optional(&self.db)
        .await
        .context("get enabled pipeline")?;

        Ok(rec)
    }
}

pub trait ReleasePipelineRegistryState {
    fn release_pipeline_registry(&self) -> ReleasePipelineRegistry;
}

impl ReleasePipelineRegistryState for State {
    fn release_pipeline_registry(&self) -> ReleasePipelineRegistry {
        ReleasePipelineRegistry {
            db: self.db.clone(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn approval_status_wire_spelling_is_screaming_snake_case() {
        assert_eq!(
            ApprovalStatus::AwaitingApproval.as_str(),
            "AWAITING_APPROVAL"
        );
        assert_eq!(ApprovalStatus::Approved.as_str(), "APPROVED");
        assert_eq!(ApprovalStatus::Rejected.as_str(), "REJECTED");

        for status in [
            ApprovalStatus::AwaitingApproval,
            ApprovalStatus::Approved,
            ApprovalStatus::Rejected,
        ] {
            let json = serde_json::to_string(&status).unwrap();
            assert_eq!(json.trim_matches('"'), status.as_str());
        }
    }

    #[test]
    fn test_validate_pipeline_simple() {
        let mut stages = PipelineStages::new();
        stages.insert("deploy-dev".into(), StageDefinition::deploy("dev", vec![]));
        stages.insert(
            "deploy-prod".into(),
            StageDefinition::deploy("prod", vec!["deploy-dev".into()]),
        );
        assert!(validate_pipeline(&stages).is_ok());
    }

    #[test]
    fn test_validate_pipeline_cycle() {
        let mut stages = PipelineStages::new();
        stages.insert("a".into(), StageDefinition::deploy("dev", vec!["b".into()]));
        stages.insert(
            "b".into(),
            StageDefinition::deploy("prod", vec!["a".into()]),
        );
        let err = validate_pipeline(&stages).unwrap_err();
        assert!(err.to_string().contains("cycle"));
    }

    #[test]
    fn test_validate_pipeline_missing_dep() {
        let mut stages = PipelineStages::new();
        stages.insert(
            "deploy".into(),
            StageDefinition::deploy("dev", vec!["nonexistent".into()]),
        );
        let err = validate_pipeline(&stages).unwrap_err();
        assert!(err.to_string().contains("does not exist"));
    }

    #[test]
    fn test_find_ready_stages() {
        let mut stages = PipelineStages::new();
        stages.insert("deploy-dev".into(), StageDefinition::deploy("dev", vec![]));
        stages.insert(
            "soak".into(),
            StageDefinition::wait(300, vec!["deploy-dev".into()]),
        );
        stages.insert(
            "deploy-prod".into(),
            StageDefinition::deploy("prod", vec!["soak".into()]),
        );

        let states = init_stage_states(&stages);
        let ready = find_ready_stages(&stages, &states);
        assert_eq!(ready, vec!["deploy-dev"]);

        let mut states = states;
        states.get_mut("deploy-dev").unwrap().status = StageStatus::Succeeded;
        let ready = find_ready_stages(&stages, &states);
        assert_eq!(ready, vec!["soak"]);

        states.get_mut("soak").unwrap().status = StageStatus::Succeeded;
        let ready = find_ready_stages(&stages, &states);
        assert_eq!(ready, vec!["deploy-prod"]);
    }

    #[test]
    fn test_serde_roundtrip() {
        let mut stages = PipelineStages::new();
        stages.insert("deploy-dev".into(), StageDefinition::deploy("dev", vec![]));
        stages.insert(
            "soak".into(),
            StageDefinition::wait(300, vec!["deploy-dev".into()]),
        );

        let json = serde_json::to_string_pretty(&stages).unwrap();
        let parsed: PipelineStages = serde_json::from_str(&json).unwrap();

        assert_eq!(stages.len(), parsed.len());
        match &parsed["deploy-dev"].config {
            StageConfig::Deploy { environment } => assert_eq!(environment, "dev"),
            _ => panic!("expected deploy stage"),
        }
        match &parsed["soak"].config {
            StageConfig::Wait { duration_seconds } => assert_eq!(*duration_seconds, 300),
            _ => panic!("expected wait stage"),
        }
    }

    #[test]
    fn test_backward_compat_json() {
        let json = r#"{
            "deploy-dev": {
                "type": "deploy",
                "depends_on": [],
                "environment": "dev"
            },
            "soak": {
                "type": "wait",
                "depends_on": ["deploy-dev"],
                "duration_seconds": 300
            }
        }"#;

        let stages: PipelineStages = serde_json::from_str(json).unwrap();
        assert_eq!(stages.len(), 2);
        assert!(matches!(
            stages["deploy-dev"].config,
            StageConfig::Deploy { .. }
        ));
        assert!(matches!(stages["soak"].config, StageConfig::Wait { .. }));
    }

    #[test]
    fn test_plan_stage_serde() {
        let mut stages = PipelineStages::new();
        stages.insert(
            "plan-prod".into(),
            StageDefinition::plan("prod", false, vec![]),
        );
        stages.insert(
            "deploy-prod".into(),
            StageDefinition::deploy("prod", vec!["plan-prod".into()]),
        );

        let json = serde_json::to_string_pretty(&stages).unwrap();
        let parsed: PipelineStages = serde_json::from_str(&json).unwrap();

        assert_eq!(parsed.len(), 2);
        match &parsed["plan-prod"].config {
            StageConfig::Plan {
                environment,
                auto_approve,
                ..
            } => {
                assert_eq!(environment, "prod");
                assert!(!auto_approve);
            }
            _ => panic!("expected plan stage"),
        }
    }

    #[test]
    fn test_plan_stage_auto_approve_serde() {
        let json = r#"{
            "plan-prod": {
                "type": "plan",
                "depends_on": [],
                "environment": "prod",
                "auto_approve": true
            }
        }"#;

        let stages: PipelineStages = serde_json::from_str(json).unwrap();
        match &stages["plan-prod"].config {
            StageConfig::Plan {
                environment,
                auto_approve,
                ..
            } => {
                assert_eq!(environment, "prod");
                assert!(auto_approve);
            }
            _ => panic!("expected plan stage"),
        }
    }

    #[test]
    fn a_destroy_plan_that_approves_itself_is_refused() {
        let mut stages = PipelineStages::new();
        stages.insert(
            "destroy-dev".into(),
            StageDefinition {
                depends_on: vec![],
                config: StageConfig::Plan {
                    environment: "dev".into(),
                    auto_approve: true,
                    destroy: true,
                    approval_policies: Vec::new(),
                    approval_policy_mode: ApprovalPolicyMode::Shadow,
                    approvers: Vec::new(),
                },
            },
        );
        let err = validate_pipeline(&stages).expect_err("auto-approved destroy");
        assert!(err.to_string().contains("approved by a person"), "{err}");
    }

    fn with_policies(auto_approve: bool, names: &[&str]) -> PipelineStages {
        let mut stages = PipelineStages::new();
        stages.insert(
            "plan-prod".into(),
            StageDefinition {
                depends_on: vec![],
                config: StageConfig::Plan {
                    environment: "prod".into(),
                    auto_approve,
                    destroy: false,
                    approval_policies: names.iter().map(|n| n.to_string()).collect(),
                    approval_policy_mode: ApprovalPolicyMode::Shadow,
                    approvers: Vec::new(),
                },
            },
        );
        stages
    }

    fn decide(
        policies: &[&str],
        routes: &[(&str, &[&str])],
        default_route: Option<&str>,
    ) -> StageDefinition {
        StageDefinition {
            depends_on: vec!["deploy-dev".into()],
            config: StageConfig::Policy {
                policies: policies.iter().map(|p| p.to_string()).collect(),
                routes: routes
                    .iter()
                    .map(|(r, ss)| (r.to_string(), ss.iter().map(|s| s.to_string()).collect()))
                    .collect(),
                default_route: default_route.map(str::to_string),
                mode: ApprovalPolicyMode::Shadow,
            },
        }
    }

    /// The design's example: dev, then a decision between staging and prod.
    fn routed_pipeline(decide_stage: StageDefinition) -> PipelineStages {
        let mut stages = PipelineStages::new();
        stages.insert("deploy-dev".into(), StageDefinition::deploy("dev", vec![]));
        stages.insert("decide".into(), decide_stage);
        stages.insert(
            "deploy-staging".into(),
            StageDefinition::deploy("staging", vec!["decide".into()]),
        );
        stages.insert(
            "plan-prod".into(),
            StageDefinition::plan("prod", false, vec!["decide".into()]),
        );
        stages
    }

    fn the_routes() -> [(&'static str, &'static [&'static str]); 2] {
        [
            ("via-staging", &["deploy-staging"]),
            ("skip-staging", &["plan-prod"]),
        ]
    }

    fn refused(stages: &PipelineStages, says: &str) {
        let err = validate_pipeline(stages).expect_err("refused");
        assert!(err.to_string().contains(says), "{err}");
    }

    /// A client that cannot read a stage type, such as forage before its
    /// stubs are regenerated, turns it into an environment-less deploy; saving
    /// that back must fail rather than change the DAG.
    #[test]
    fn a_deploy_or_plan_stage_without_an_environment_is_refused() {
        let mut stages = PipelineStages::new();
        stages.insert("decide".into(), StageDefinition::deploy("", vec![]));
        refused(&stages, "deploy stage 'decide' has no environment");
        let mut stages = PipelineStages::new();
        stages.insert(
            "plan-prod".into(),
            StageDefinition::plan(" ", false, vec![]),
        );
        refused(&stages, "plan stage 'plan-prod' has no environment");
    }

    #[test]
    fn a_policy_stage_with_routes_and_a_default_route_is_valid() {
        validate_pipeline(&routed_pipeline(decide(
            &["route-by-change"],
            &the_routes(),
            Some("via-staging"),
        )))
        .expect("valid");
    }

    #[test]
    fn a_policy_stage_without_routes_is_valid_and_needs_no_default() {
        validate_pipeline(&routed_pipeline(decide(&["route-by-change"], &[], None)))
            .expect("valid");
    }

    #[test]
    fn a_policy_stage_names_one_to_sixteen_distinct_policies() {
        refused(
            &routed_pipeline(decide(&[], &[], None)),
            "names no policies",
        );
        let many: Vec<String> = (0..=MAX_APPROVAL_POLICIES)
            .map(|i| format!("p{i}"))
            .collect();
        let many: Vec<&str> = many.iter().map(String::as_str).collect();
        refused(
            &routed_pipeline(decide(&many, &[], None)),
            "the limit is 16",
        );
        refused(
            &routed_pipeline(decide(&["Route By Change"], &[], None)),
            "not a policy name",
        );
        refused(&routed_pipeline(decide(&["a", "a"], &[], None)), "twice");
    }

    #[test]
    fn a_route_name_is_lowercase_letters_digits_and_dashes() {
        refused(
            &routed_pipeline(decide(
                &["p"],
                &[
                    ("Via_Staging", &["deploy-staging"]),
                    ("skip-staging", &["plan-prod"]),
                ],
                Some("skip-staging"),
            )),
            "not a route name",
        );
    }

    #[test]
    fn a_route_lists_only_stages_that_exist() {
        refused(
            &routed_pipeline(decide(
                &["p"],
                &[
                    ("via-staging", &["deploy-staging", "deploy-qa"]),
                    ("skip-staging", &["plan-prod"]),
                ],
                Some("via-staging"),
            )),
            "'deploy-qa', which does not exist",
        );
    }

    #[test]
    fn a_route_lists_only_stages_that_depend_on_the_policy_stage() {
        refused(
            &routed_pipeline(decide(
                &["p"],
                &[
                    ("via-staging", &["deploy-staging"]),
                    ("skip-staging", &["plan-prod", "deploy-dev"]),
                ],
                Some("via-staging"),
            )),
            "'deploy-dev', which does not depend on 'decide'",
        );
    }

    #[test]
    fn a_stage_is_on_exactly_one_route() {
        refused(
            &routed_pipeline(decide(
                &["p"],
                &[
                    ("via-staging", &["deploy-staging", "plan-prod"]),
                    ("skip-staging", &["plan-prod"]),
                ],
                Some("via-staging"),
            )),
            "a stage is on exactly one route",
        );
        refused(
            &routed_pipeline(decide(
                &["p"],
                &[("via-staging", &["deploy-staging"])],
                Some("via-staging"),
            )),
            "'plan-prod' depends on it without being on",
        );
    }

    #[test]
    fn routes_need_a_default_route_that_is_one_of_them() {
        refused(
            &routed_pipeline(decide(&["p"], &the_routes(), None)),
            "needs a default_route",
        );
        refused(
            &routed_pipeline(decide(&["p"], &the_routes(), Some("via-qa"))),
            "default_route 'via-qa' is not one of its routes",
        );
        refused(
            &routed_pipeline(decide(&["p"], &[], Some("via-staging"))),
            "declares no routes",
        );
    }

    #[test]
    fn a_policy_stage_mode_is_shadow_until_enforcement_is_signed_off() {
        let err =
            ApprovalPolicyMode::parse_field("decide", "mode", "enforce").expect_err("refused");
        assert!(err.to_string().contains("not available yet"), "{err}");
        assert!(err.to_string().contains("'decide': mode"), "{err}");
        assert_eq!(
            ApprovalPolicyMode::parse_field("decide", "mode", "shadow").unwrap(),
            ApprovalPolicyMode::Shadow
        );
    }

    #[test]
    fn a_cycle_through_a_policy_stage_is_refused() {
        let mut stages = routed_pipeline(decide(&["p"], &[], None));
        stages.get_mut("deploy-dev").unwrap().depends_on = vec!["deploy-staging".into()];
        refused(&stages, "cycle");
    }

    #[test]
    fn a_policy_stage_round_trips_through_its_stored_form() {
        let stages: PipelineStages = serde_json::from_value(serde_json::json!({
            "decide": {"type": "policy", "policies": ["route-by-change"], "depends_on": [],
                       "routes": {"via-staging": ["deploy-staging"]},
                       "default_route": "via-staging", "mode": "shadow"}
        }))
        .unwrap();
        let json = serde_json::to_value(&stages).unwrap();
        assert_eq!(json["decide"]["type"], "policy");
        assert_eq!(json["decide"]["routes"]["via-staging"][0], "deploy-staging");
        assert!(
            json["decide"].get("mode").is_none(),
            "shadow is the default"
        );
        assert_eq!(stages["decide"].config.stage_type(), StageType::Policy);
    }

    #[test]
    fn a_skipped_stage_is_finished_and_skips_what_depends_on_it() {
        let stages = routed_pipeline(decide(&["p"], &[], None));
        let mut states = init_stage_states(&stages);
        states.get_mut("decide").unwrap().status = StageStatus::Skipped;
        assert!(has_skipped_dependency("plan-prod", &stages, &states));
        assert!(!has_failed_dependency("plan-prod", &stages, &states));
        for state in states.values_mut() {
            state.status = StageStatus::Skipped;
        }
        assert!(is_pipeline_complete(&states));
        let read: StageStatus = serde_json::from_str("\"SKIPPED\"").unwrap();
        assert_eq!(read, StageStatus::Skipped);
    }

    #[test]
    fn shadow_approval_policies_may_sit_beside_auto_approve() {
        validate_pipeline(&with_policies(true, &["image-only"])).expect("valid");
        validate_pipeline(&with_policies(false, &["image-only", "no-iam"])).expect("valid");
    }

    #[test]
    fn an_approval_policy_name_must_be_a_policy_name() {
        let err = validate_pipeline(&with_policies(false, &["Image Only"])).expect_err("invalid");
        assert!(err.to_string().contains("not a policy name"), "{err}");
        let err = validate_pipeline(&with_policies(false, &["a", "a"])).expect_err("twice");
        assert!(err.to_string().contains("twice"), "{err}");
    }

    #[test]
    fn enforce_mode_is_refused_until_it_is_signed_off() {
        let err = ApprovalPolicyMode::parse("plan-prod", "enforce").expect_err("enforce");
        assert!(err.to_string().contains("not available yet"), "{err}");
        assert_eq!(
            ApprovalPolicyMode::parse("plan-prod", "").unwrap(),
            ApprovalPolicyMode::Shadow
        );
        assert!(ApprovalPolicyMode::parse("plan-prod", "loud").is_err());
    }

    #[test]
    fn a_plan_stage_without_policies_serializes_as_before() {
        let stages = with_policies(false, &[]);
        let json = serde_json::to_value(&stages).unwrap();
        assert!(json["plan-prod"].get("approval_policies").is_none());
        assert!(json["plan-prod"].get("approval_policy_mode").is_none());
    }

    #[test]
    fn a_mode_this_server_does_not_know_reads_as_shadow() {
        let stages: PipelineStages = serde_json::from_value(serde_json::json!({
            "plan-prod": {
                "type": "plan",
                "environment": "prod",
                "approval_policies": ["image-only"],
                "approval_policy_mode": "enforce"
            }
        }))
        .unwrap();
        match &stages["plan-prod"].config {
            StageConfig::Plan {
                approval_policies,
                approval_policy_mode,
                ..
            } => {
                assert_eq!(approval_policies, &["image-only".to_string()]);
                assert_eq!(*approval_policy_mode, ApprovalPolicyMode::Shadow);
            }
            _ => panic!("expected plan stage"),
        }
    }

    #[test]
    fn a_gated_destroy_plan_followed_by_a_deploy_is_valid() {
        let mut stages = PipelineStages::new();
        stages.insert(
            "destroy-dev".into(),
            StageDefinition::destroy_plan("dev", vec![]),
        );
        stages.insert(
            "apply-dev".into(),
            StageDefinition::deploy("dev", vec!["destroy-dev".into()]),
        );
        validate_pipeline(&stages).expect("valid");
    }

    #[test]
    fn a_plan_stage_saved_before_approvers_reads_and_writes_unchanged() {
        let json = serde_json::json!({
            "plan-prod": {"type": "plan", "depends_on": [], "environment": "prod",
                          "auto_approve": false, "destroy": false}
        });
        let stages: PipelineStages = serde_json::from_value(json.clone()).unwrap();
        assert!(matches!(
            &stages["plan-prod"].config,
            StageConfig::Plan { approvers, .. } if approvers.is_empty()
        ));
        assert_eq!(serde_json::to_value(&stages).unwrap(), json);
    }

    #[test]
    fn a_plan_stage_naming_an_approver_twice_is_refused() {
        let stages: PipelineStages = serde_json::from_value(serde_json::json!({
            "plan-prod": {"type": "plan", "environment": "prod",
                          "approvers": ["kjuulh", "kjuulh"]}
        }))
        .unwrap();
        let err = validate_pipeline(&stages).expect_err("duplicate approver");
        assert!(err.to_string().contains("twice"), "{err}");
    }

    #[test]
    fn destroy_defaults_false_so_existing_pipelines_are_unchanged() {
        let json = r#"{"plan-prod": {"type": "plan", "depends_on": [], "environment": "prod"}}"#;
        let stages: PipelineStages = serde_json::from_str(json).unwrap();
        assert!(matches!(
            stages["plan-prod"].config,
            StageConfig::Plan { destroy: false, .. }
        ));
    }

    #[test]
    fn test_plan_stage_auto_approve_defaults_false() {
        let json = r#"{
            "plan-prod": {
                "type": "plan",
                "depends_on": [],
                "environment": "prod"
            }
        }"#;

        let stages: PipelineStages = serde_json::from_str(json).unwrap();
        match &stages["plan-prod"].config {
            StageConfig::Plan { auto_approve, .. } => {
                assert!(!auto_approve);
            }
            _ => panic!("expected plan stage"),
        }
    }

    #[test]
    fn test_plan_then_deploy_pipeline() {
        let mut stages = PipelineStages::new();
        stages.insert(
            "plan-prod".into(),
            StageDefinition::plan("prod", false, vec![]),
        );
        stages.insert(
            "deploy-prod".into(),
            StageDefinition::deploy("prod", vec!["plan-prod".into()]),
        );

        assert!(validate_pipeline(&stages).is_ok());

        let states = init_stage_states(&stages);
        let ready = find_ready_stages(&stages, &states);
        assert_eq!(ready, vec!["plan-prod"]);

        let mut states = states;
        states.get_mut("plan-prod").unwrap().status = StageStatus::Succeeded;
        let ready = find_ready_stages(&stages, &states);
        assert_eq!(ready, vec!["deploy-prod"]);
    }

    #[test]
    fn test_approval_status_serde() {
        let state = StageState {
            status: StageStatus::Active,
            approval_status: Some(ApprovalStatus::AwaitingApproval),
            ..StageState::pending()
        };

        let json = serde_json::to_string(&state).unwrap();
        assert!(json.contains("AWAITING_APPROVAL"));

        let parsed: StageState = serde_json::from_str(&json).unwrap();
        assert_eq!(
            parsed.approval_status,
            Some(ApprovalStatus::AwaitingApproval)
        );
    }
}

#[cfg(test)]
mod gate_tests {
    use super::*;

    fn req(signal: &str, accept: &[&str]) -> SignalRequirement {
        SignalRequirement {
            signal: signal.to_string(),
            accept: accept.iter().map(|s| s.to_string()).collect(),
        }
    }

    fn gate_pipeline(requires: Vec<SignalRequirement>, timeout_seconds: i64) -> PipelineStages {
        let mut stages = PipelineStages::new();
        stages.insert(
            "deploy-demo".into(),
            StageDefinition::deploy("demo", vec![]),
        );
        stages.insert(
            "await-demo".into(),
            StageDefinition::gate(
                requires,
                timeout_seconds,
                GateTimeout::Fail,
                vec!["deploy-demo".into()],
            ),
        );
        stages
    }

    #[test]
    fn a_well_formed_gate_validates() {
        let stages = gate_pipeline(vec![req("rollout", &["HEALTHY"])], 600);
        validate_pipeline(&stages).expect("should validate");
    }

    #[test]
    fn a_gate_with_no_requirements_is_rejected() {
        let stages = gate_pipeline(vec![], 600);
        let err = validate_pipeline(&stages).unwrap_err().to_string();
        assert!(err.contains("requires no signals"), "got: {err}");
    }

    #[test]
    fn a_gate_without_a_timeout_is_rejected() {
        for timeout in [0, -1] {
            let stages = gate_pipeline(vec![req("rollout", &["HEALTHY"])], timeout);
            let err = validate_pipeline(&stages).unwrap_err().to_string();
            assert!(err.contains("never times out"), "got: {err}");
        }
    }

    #[test]
    fn a_gate_waiting_for_an_impossible_status_is_rejected() {
        let stages = gate_pipeline(vec![req("rollout", &["HEALTY"])], 600);
        let err = validate_pipeline(&stages).unwrap_err().to_string();
        assert!(
            err.contains("not a status any reporter can send"),
            "got: {err}"
        );
        assert!(
            err.contains("HEALTY"),
            "should name the offending value: {err}"
        );
    }

    #[test]
    fn a_requirement_with_no_signal_name_is_rejected() {
        let stages = gate_pipeline(vec![req("  ", &["HEALTHY"])], 600);
        let err = validate_pipeline(&stages).unwrap_err().to_string();
        assert!(err.contains("no signal name"), "got: {err}");
    }

    #[test]
    fn an_omitted_accept_list_means_healthy() {
        assert_eq!(req("rollout", &[]).accepted(), vec!["HEALTHY".to_string()]);
        let stages = gate_pipeline(vec![req("rollout", &[])], 600);
        validate_pipeline(&stages).expect("should validate");
    }

    #[test]
    fn on_timeout_defaults_to_fail() {
        assert_eq!(GateTimeout::default(), GateTimeout::Fail);
    }

    #[test]
    fn a_gate_round_trips_through_the_stored_json() {
        let json = r#"{
            "deploy-demo": {"type": "deploy", "environment": "platform-dev"},
            "await-demo": {
                "type": "gate",
                "requires": [{"signal": "rollout", "in": ["HEALTHY"]}],
                "timeout_seconds": 600,
                "depends_on": ["deploy-demo"]
            },
            "deploy-finance": {
                "type": "deploy", "environment": "finance",
                "depends_on": ["await-demo"]
            }
        }"#;
        let stages: PipelineStages = serde_json::from_str(json).expect("parses");
        validate_pipeline(&stages).expect("validates");

        let gate = &stages["await-demo"];
        assert_eq!(gate.depends_on, vec!["deploy-demo".to_string()]);
        assert_eq!(gate.config.stage_type(), StageType::Gate);
        match &gate.config {
            StageConfig::Gate {
                requires,
                timeout_seconds,
                on_timeout,
            } => {
                assert_eq!(requires.len(), 1);
                assert_eq!(requires[0].signal, "rollout");
                assert_eq!(requires[0].accepted(), vec!["HEALTHY".to_string()]);
                assert_eq!(*timeout_seconds, 600);
                assert_eq!(*on_timeout, GateTimeout::Fail);
            }
            other => panic!("expected a gate, got {other:?}"),
        }

        let back = serde_json::to_string(&stages).expect("serialises");
        let again: PipelineStages = serde_json::from_str(&back).expect("re-parses");
        assert_eq!(again["await-demo"].config.stage_type(), StageType::Gate);
    }

    #[test]
    fn a_stage_behind_an_unsatisfied_gate_is_not_ready() {
        let stages = {
            let mut s = gate_pipeline(vec![req("rollout", &["HEALTHY"])], 600);
            s.insert(
                "deploy-finance".into(),
                StageDefinition::deploy("finance", vec!["await-demo".into()]),
            );
            s
        };
        let mut states = init_stage_states(&stages);
        states.insert(
            "deploy-demo".into(),
            StageState {
                status: StageStatus::Succeeded,
                ..StageState::pending()
            },
        );
        states.insert(
            "await-demo".into(),
            StageState {
                status: StageStatus::Active,
                ..StageState::pending()
            },
        );

        let ready = find_ready_stages(&stages, &states);
        assert!(
            !ready.contains(&"deploy-finance".to_string()),
            "finance must wait for the gate; ready = {ready:?}"
        );

        states.insert(
            "await-demo".into(),
            StageState {
                status: StageStatus::Succeeded,
                ..StageState::pending()
            },
        );
        let ready = find_ready_stages(&stages, &states);
        assert!(
            ready.contains(&"deploy-finance".to_string()),
            "ready = {ready:?}"
        );
    }
}
