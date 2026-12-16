use chrono::{DateTime, Utc};
use forest_grpc_interface::{
    PipelineRunStageStatus as Status, PipelineRunStageType as Kind, PipelineStageState,
};
use sqlx::{PgPool, Postgres, QueryBuilder};
use uuid::Uuid;

use super::{SUMMARY, is_active};
use crate::{
    persistence::repositories::release_intents::{Intent, Step},
    queries::get_release_intent::{Scope, Seek},
};

pub(crate) struct DetailSnapshot {
    pub(crate) intent: Intent,
    pub(crate) stages: Vec<DisplayStage>,
    pub(crate) steps: Vec<Step>,
}

#[derive(sqlx::FromRow)]
pub(crate) struct DisplayStage {
    stage_id: String,
    stage_type: String,
    status: String,
    environment: Option<String>,
    depends_on: Vec<String>,
    approval_status: Option<String>,
    approval_reason: Option<String>,
    queued_at: Option<DateTime<Utc>>,
    started_at: Option<DateTime<Utc>>,
    completed_at: Option<DateTime<Utc>>,
    wait_until: Option<DateTime<Utc>>,
    gate_deadline: Option<DateTime<Utc>>,
    gate_waiting_on: Vec<String>,
    auto_approve: Option<bool>,
    duration_seconds: Option<i64>,
    release_ids: Vec<String>,
    error_message: Option<String>,
    pub(crate) ready: bool,
}

impl From<DisplayStage> for PipelineStageState {
    fn from(row: DisplayStage) -> Self {
        let stage_type = match row.stage_type.as_str() {
            "deploy" => Kind::Deploy,
            "wait" => Kind::Wait,
            "plan" => Kind::Plan,
            "gate" => Kind::Gate,
            "policy" => Kind::Policy,
            _ => unreachable!("stage type has a database constraint"),
        };
        let status = match row.status.as_str() {
            "PENDING" => Status::Pending,
            "ACTIVE" => Status::Active,
            "SUCCEEDED" => Status::Succeeded,
            "FAILED" => Status::Failed,
            "CANCELLED" => Status::Cancelled,
            "SUPERSEDED" => Status::Superseded,
            "SKIPPED" => Status::Skipped,
            _ => unreachable!("stage status has a database constraint"),
        };
        Self {
            stage_id: row.stage_id,
            depends_on: row.depends_on,
            stage_type: stage_type as i32,
            status: status as i32,
            environment: row.environment,
            approval_status: row.approval_status,
            approval_reason: row.approval_reason,
            queued_at: row.queued_at.map(|t| t.to_rfc3339()),
            started_at: row.started_at.map(|t| t.to_rfc3339()),
            completed_at: row.completed_at.map(|t| t.to_rfc3339()),
            wait_until: row.wait_until.map(|t| t.to_rfc3339()),
            gate_deadline: row.gate_deadline.map(|t| t.to_rfc3339()),
            gate_waiting_on: row.gate_waiting_on,
            auto_approve: row.auto_approve,
            duration_seconds: row.duration_seconds,
            release_ids: row.release_ids,
            error_message: row.error_message,
        }
    }
}

pub(crate) async fn read(
    pool: &PgPool,
    generation: i64,
    scope: &Scope,
    id: Uuid,
    stages: Option<Option<&str>>,
    steps: Option<Option<Seek>>,
    limit: i64,
) -> sqlx::Result<Option<DetailSnapshot>> {
    let mut tx = pool.begin().await?;
    sqlx::query("SET TRANSACTION ISOLATION LEVEL REPEATABLE READ READ ONLY")
        .execute(&mut *tx)
        .await?;
    if !is_active(&mut tx, generation).await? {
        return Ok(None);
    }
    let mut query = QueryBuilder::<Postgres>::new(SUMMARY);
    query
        .push_bind(scope.org_id)
        .push(" AND i.generation = ")
        .push_bind(generation)
        .push(" AND i.intent_id = ")
        .push_bind(id)
        .push(" AND p.organisation = ")
        .push_bind(&scope.organisation)
        .push(" AND i.details_complete");
    if let Some(project) = scope.project {
        query.push(" AND i.project_id = ").push_bind(project);
    }
    let intent = query
        .build_query_as::<Intent>()
        .fetch_optional(&mut *tx)
        .await?;
    let Some(intent) = intent else {
        return Ok(None);
    };
    let stage_rows = if let Some(after) = stages {
        sqlx::query_as(
            "SELECT s.*,
                CASE WHEN src.updated = i.updated_at
                  AND src.stage_states -> s.stage_id ->> 'status' = s.status
                  THEN src.stage_states -> s.stage_id ->> 'error_message' END AS error_message,
                CASE WHEN src.updated = i.updated_at
                  AND src.stage_states -> s.stage_id ->> 'approval_status' = s.approval_status
                  THEN src.stage_states -> s.stage_id ->> 'approval_reason' END AS approval_reason,
                s.status = 'PENDING' AND s.stage_type IN ('deploy','plan') AND NOT EXISTS (
                    SELECT FROM unnest(s.depends_on) AS dependency(id)
                    LEFT JOIN forest_release_stage d
                        ON (d.org_id,d.generation,d.project_id,d.intent_id,d.stage_id) = ($1,$2,$3,$4,dependency.id)
                    WHERE d.status IS DISTINCT FROM 'SUCCEEDED'
                ) AS ready
             FROM forest_release_stage s
             JOIN forest_release_intent_summary i USING (org_id,generation,project_id,intent_id)
             LEFT JOIN release_intents src ON (src.project_id,src.id) = (s.project_id,s.intent_id)
             WHERE (s.org_id,s.generation,s.project_id,s.intent_id) = ($1,$2,$3,$4)
               AND ($5::text IS NULL OR s.stage_id > $5 COLLATE \"C\")
             ORDER BY s.stage_id LIMIT $6",
        )
        .bind(scope.org_id).bind(generation).bind(intent.project_id).bind(id)
        .bind(after).bind(limit).fetch_all(&mut *tx).await?
    } else {
        Vec::new()
    };
    let step_rows = if let Some(after) = steps {
        sqlx::query_as(
            "SELECT s.release_id, s.stage_id, d.name AS destination_name, d.environment,
                    s.status, s.queued_at, s.assigned_at, s.started_at, s.completed_at, s.retry_count,
                    left(src.error_message, 1024) AS error_message
             FROM forest_release_step s JOIN destinations d ON d.id = s.destination_id AND d.organisation = $5
             LEFT JOIN release_states src ON (src.release_id,src.release_intent_id,src.project_id,src.status)
                    = (s.release_id,s.intent_id,s.project_id,s.status)
                    AND src.completed_at IS NOT DISTINCT FROM s.completed_at
             WHERE (s.org_id,s.generation,s.project_id,s.intent_id) = ($1,$2,$3,$4)
               AND ($6::timestamptz IS NULL OR (s.queued_at,s.release_id) > ($6,$7))
             ORDER BY s.queued_at,s.release_id LIMIT $8",
        )
        .bind(scope.org_id).bind(generation).bind(intent.project_id).bind(id).bind(&scope.organisation)
        .bind(after.map(|p| p.at)).bind(after.map(|p| p.id)).bind(limit)
        .fetch_all(&mut *tx).await?
    } else {
        Vec::new()
    };
    tx.commit().await?;
    Ok(Some(DetailSnapshot {
        intent,
        stages: stage_rows,
        steps: step_rows,
    }))
}
