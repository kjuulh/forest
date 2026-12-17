use forest_domain::policies::config::PolicyType;

use uuid::Uuid;

use crate::{
    State,
    services::{
        policy::{PolicyRegistry, PolicyRegistryState},
        release_event_store::{ReleaseEventStore, ReleaseEventStoreState, ReleaseIntentRow},
    },
};

#[derive(Clone)]
pub(crate) struct ReleaseIntentDisplay {
    pub(crate) db: sqlx::PgPool,
    pub(crate) policy: PolicyRegistry,
    pub(crate) events: ReleaseEventStore,
}

pub(crate) trait ReleaseIntentDisplayState {
    fn release_intent_display(&self) -> ReleaseIntentDisplay;
}

impl ReleaseIntentDisplayState for State {
    fn release_intent_display(&self) -> ReleaseIntentDisplay {
        ReleaseIntentDisplay {
            db: self.db.clone(),
            policy: self.policy_registry(),
            events: self.release_event_store(),
        }
    }
}

pub(crate) fn stage_status_to_proto(
    status: &forest_domain::release_pipelines::StageStatus,
) -> forest_grpc_interface::PipelineRunStageStatus {
    use forest_domain::release_pipelines::StageStatus;
    match status {
        StageStatus::Pending => forest_grpc_interface::PipelineRunStageStatus::Pending,
        StageStatus::Active => forest_grpc_interface::PipelineRunStageStatus::Active,
        StageStatus::Succeeded => forest_grpc_interface::PipelineRunStageStatus::Succeeded,
        StageStatus::Failed => forest_grpc_interface::PipelineRunStageStatus::Failed,
        StageStatus::Cancelled => forest_grpc_interface::PipelineRunStageStatus::Cancelled,
        StageStatus::Superseded => forest_grpc_interface::PipelineRunStageStatus::Superseded,
        StageStatus::Skipped => forest_grpc_interface::PipelineRunStageStatus::Skipped,
    }
}

pub(crate) fn stage_def_to_type_fields(
    config: &forest_domain::release_pipelines::StageConfig,
) -> (i32, Option<String>, Option<i64>, Option<bool>) {
    use forest_domain::release_pipelines::StageConfig;
    match config {
        StageConfig::Deploy { environment } => (
            forest_grpc_interface::PipelineRunStageType::Deploy as i32,
            Some(environment.clone()),
            None,
            None,
        ),
        StageConfig::Wait { duration_seconds } => (
            forest_grpc_interface::PipelineRunStageType::Wait as i32,
            None,
            Some(*duration_seconds),
            None,
        ),
        StageConfig::Plan {
            environment,
            auto_approve,
            ..
        } => (
            forest_grpc_interface::PipelineRunStageType::Plan as i32,
            Some(environment.clone()),
            None,
            Some(*auto_approve),
        ),
        StageConfig::Gate { .. } => (
            forest_grpc_interface::PipelineRunStageType::Gate as i32,
            None,
            None,
            None,
        ),
        StageConfig::Policy { .. } => (
            forest_grpc_interface::PipelineRunStageType::Policy as i32,
            None,
            None,
            None,
        ),
    }
}

pub(crate) async fn plan_wait(state: &ReleaseIntentDisplay, release_id: &Uuid) -> Option<String> {
    let release = state.events.get_release_state(release_id).await.ok()?;
    crate::services::plan_guard::wait_reason(&state.db, &release).await
}

pub(crate) fn show_plan_wait(
    stages: &mut [forest_grpc_interface::PipelineStageState],
    stage_id: Option<&str>,
    reason: &str,
) {
    let Some(stage) = stages
        .iter_mut()
        .find(|st| Some(st.stage_id.as_str()) == stage_id)
    else {
        return;
    };
    if stage.error_message.is_none() {
        stage.error_message = Some(reason.to_owned());
    }
}

pub(crate) type PolicyBlockerCache =
    std::collections::HashMap<Uuid, std::collections::HashMap<String, Option<String>>>;

pub(crate) async fn release_policy_blocker(
    state: &ReleaseIntentDisplay,
    release_intent_id: &Uuid,
    environment: &str,
    cache: &mut PolicyBlockerCache,
) -> Option<String> {
    let blockers = cache.entry(*release_intent_id).or_default();
    if let Some(reason) = blockers.get(environment) {
        return reason.clone();
    }
    let result: anyhow::Result<Option<String>> = async {
        let (project_id, artifact_id, branch) = sqlx::query_as::<_, (Uuid, Uuid, Option<String>)>(
            "SELECT i.project_id, i.artifact, a.ref->>'commit_branch'
                 FROM release_intents i
                 JOIN annotations a ON a.id = i.annotation_id
                 WHERE i.id = $1",
        )
        .bind(release_intent_id)
        .fetch_one(&state.db)
        .await?;
        let evaluations = state
            .policy
            .evaluate_for_environment(
                &project_id,
                environment,
                branch.as_deref(),
                None,
                Some(&artifact_id),
            )
            .await?;
        Ok(evaluations
            .iter()
            .find(|eval| !eval.passed && eval.policy_type == PolicyType::BranchRestriction)
            .or_else(|| {
                evaluations
                    .iter()
                    .find(|eval| !eval.passed && eval.policy_type == PolicyType::SoakTime)
            })
            .map(|eval| format!("policy '{}': {}", eval.policy_name, eval.reason)))
    }
    .await;

    let reason = match result {
        Ok(reason) => reason,
        Err(_) => {
            tracing::warn!(
                %release_intent_id,
                environment,
                "release status: policies could not be evaluated"
            );
            Some(format!(
                "policies could not be evaluated for this artifact in {environment}; release remains blocked"
            ))
        }
    };
    blockers.insert(environment.to_owned(), reason.clone());
    reason
}

pub(crate) async fn intent_to_stage_states(
    state: &ReleaseIntentDisplay,
    intent: &ReleaseIntentRow,
    cache: &mut PolicyBlockerCache,
) -> Vec<forest_grpc_interface::PipelineStageState> {
    use forest_domain::release_pipelines::{
        PipelineStages, StageConfig, StageStates, find_ready_stages,
    };

    let Some(ref stages_json) = intent.stages else {
        return Vec::new();
    };

    let stages: PipelineStages = match serde_json::from_value(stages_json.clone()) {
        Ok(s) => s,
        Err(_) => return Vec::new(),
    };

    let stage_states: StageStates = intent
        .stage_states
        .as_ref()
        .and_then(|v| serde_json::from_value(v.clone()).ok())
        .unwrap_or_default();

    let mut blockers = std::collections::HashMap::new();
    for id in find_ready_stages(&stages, &stage_states) {
        let environment = match &stages[&id].config {
            StageConfig::Deploy { environment } | StageConfig::Plan { environment, .. } => {
                environment
            }
            _ => continue,
        };
        if let Some(reason) =
            release_policy_blocker(state, &intent.release_intent_id, environment, cache).await
        {
            blockers.insert(id, reason);
        }
    }

    stages
        .iter()
        .map(|(id, def)| {
            let (stage_type, environment, duration_seconds, auto_approve) =
                stage_def_to_type_fields(&def.config);
            let state = stage_states.get(id);

            let (
                status,
                queued_at,
                started_at,
                completed_at,
                error_message,
                wait_until,
                release_ids,
                approval_status,
            ) = if let Some(s) = state {
                (
                    stage_status_to_proto(&s.status) as i32,
                    s.queued_at.clone(),
                    s.started_at.clone(),
                    s.completed_at.clone(),
                    s.error_message.clone(),
                    s.wait_until.clone(),
                    s.release_ids.clone().unwrap_or_default(),
                    s.approval_status.map(|a| a.as_str().to_string()),
                )
            } else {
                (
                    forest_grpc_interface::PipelineRunStageStatus::Pending as i32,
                    None,
                    None,
                    None,
                    None,
                    None,
                    Vec::new(),
                    None,
                )
            };

            forest_grpc_interface::PipelineStageState {
                stage_id: id.clone(),
                depends_on: def.depends_on.clone(),
                stage_type,
                status,
                queued_at,
                started_at,
                completed_at,
                error_message: blockers.remove(id).or(error_message),
                environment,
                duration_seconds,
                wait_until,
                release_ids,
                approval_status,
                approval_reason: state.and_then(|s| s.approval_reason.clone()),
                gate_deadline: state.and_then(|s| s.gate_deadline.clone()),
                gate_waiting_on: state
                    .and_then(|s| s.gate_waiting_on.clone())
                    .unwrap_or_default(),
                auto_approve,
            }
        })
        .collect()
}
