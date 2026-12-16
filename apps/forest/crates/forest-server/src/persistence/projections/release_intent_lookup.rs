use anyhow::Context;
use chrono::{DateTime, Utc};
use mire::{EventStore, ReadDirection, StreamQuery};
use serde::{Deserialize, Serialize};
use sqlx::{PgConnection, PgPool, Postgres, QueryBuilder};
use uuid::Uuid;

mod detail;
pub(crate) use detail::read as read_detail;

use crate::{
    domains::release_intent_display::{IntentKey, stream_id},
    persistence::repositories::release_intents::{DETAIL_JSON_MAX, Intent},
    queries::get_release_intent::{Scope, Seek},
};
use forest_domain::release_pipelines::{PipelineStages, StageConfig, StageStates, StageStatus};

pub(crate) const BATCH: i64 = 16;
const MAX_STEPS: i64 = 1024;

#[derive(sqlx::FromRow)]
struct SourceIntent {
    artifact_id: Uuid,
    annotation_id: Uuid,
    slug: Option<String>,
    status: String,
    created_at: DateTime<Utc>,
    updated_at: DateTime<Utc>,
    stages: Option<serde_json::Value>,
    stage_states: Option<serde_json::Value>,
    detail_clipped: bool,
    active: bool,
}

#[derive(Serialize)]
struct StageFact {
    stage_id: String,
    stage_type: &'static str,
    environment: Option<String>,
    depends_on: Vec<String>,
    status: StageStatus,
    approval_status: Option<forest_domain::release_pipelines::ApprovalStatus>,
    queued_at: Option<String>,
    started_at: Option<String>,
    completed_at: Option<String>,
    wait_until: Option<String>,
    gate_deadline: Option<String>,
    gate_waiting_on: Vec<String>,
    auto_approve: Option<bool>,
    duration_seconds: Option<i64>,
    release_ids: Vec<String>,
}

#[derive(Serialize, sqlx::FromRow)]
struct StepFact {
    release_id: Uuid,
    stage_id: Option<String>,
    destination_id: Uuid,
    status: String,
    queued_at: DateTime<Utc>,
    assigned_at: Option<DateTime<Utc>>,
    started_at: Option<DateTime<Utc>>,
    completed_at: Option<DateTime<Utc>>,
    retry_count: i32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct SourcePosition {
    pub(crate) stream_version: i64,
    pub(crate) transaction_id: u64,
    pub(crate) global_position: i64,
}

pub(crate) async fn source_head(
    conn: &mut PgConnection,
    intent_id: Uuid,
) -> anyhow::Result<Option<SourcePosition>> {
    Ok(last_notice(conn, intent_id)
        .await?
        .map(|event| SourcePosition {
            stream_version: event.stream_version,
            transaction_id: event.transaction_id,
            global_position: event.global_position,
        }))
}

pub(crate) async fn last_notice(
    conn: &mut PgConnection,
    intent_id: Uuid,
) -> anyhow::Result<Option<mire::RecordedEvent>> {
    Ok(EventStore::read_stream_with(
        conn,
        &stream_id(intent_id),
        StreamQuery {
            direction: ReadDirection::Backward,
            from_version: 0,
            limit: 1,
        },
    )
    .await?
    .pop())
}

pub(crate) async fn is_active(conn: &mut PgConnection, generation: i64) -> sqlx::Result<bool> {
    sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM forest_release_projection_generation WHERE generation = $1 AND active)",
    )
    .bind(generation)
    .fetch_one(conn)
    .await
}

const SUMMARY: &str =
    "SELECT i.intent_id AS id, i.project_id, p.project, i.artifact_id, i.annotation_id,
            i.slug, i.created_at AS created, i.status
     FROM forest_release_intent_summary i JOIN projects p ON p.id = i.project_id
     WHERE NOT i.tombstoned AND i.org_id = ";

pub(crate) async fn list(
    pool: &PgPool,
    generation: i64,
    scope: &Scope,
    artifact: Option<Uuid>,
    after: Option<Seek>,
    limit: usize,
) -> sqlx::Result<Option<Vec<Intent>>> {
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
        .push(" AND p.organisation = ")
        .push_bind(&scope.organisation);
    if let Some(project) = scope.project {
        query.push(" AND i.project_id = ").push_bind(project);
    }
    if let Some(artifact) = artifact {
        query.push(" AND i.artifact_id = ").push_bind(artifact);
    }
    if let Some(after) = after {
        query
            .push(" AND (i.created_at, i.intent_id) < (")
            .push_bind(after.at)
            .push(", ")
            .push_bind(after.id)
            .push(")");
    }
    let rows = query
        .push(" ORDER BY i.created_at DESC, i.intent_id DESC LIMIT ")
        .push_bind(limit as i64)
        .build_query_as()
        .fetch_all(&mut *tx)
        .await?;
    tx.commit().await?;
    Ok(Some(rows))
}

pub(crate) async fn contains(
    pool: &PgPool,
    generation: i64,
    key: IntentKey,
    stream_version: i64,
) -> sqlx::Result<bool> {
    sqlx::query_scalar(
        "SELECT EXISTS(
            SELECT 1 FROM forest_release_intent_summary i
            JOIN forest_release_projection_generation g USING (generation)
            WHERE g.active AND i.generation = $1 AND i.org_id = $2
              AND i.project_id = $3 AND i.intent_id = $4 AND NOT i.tombstoned
              AND i.stream_version >= $5
        )",
    )
    .bind(generation)
    .bind(key.org_id)
    .bind(key.project_id)
    .bind(key.intent_id)
    .bind(stream_version)
    .fetch_one(pool)
    .await
}

pub(crate) async fn scan_keys(
    pool: &PgPool,
    after: Option<Uuid>,
) -> sqlx::Result<(Vec<IntentKey>, Option<Uuid>)> {
    let rows: Vec<(Uuid, Option<Uuid>, Option<Uuid>)> = sqlx::query_as(
        "SELECT i.id AS intent_id, o.id AS org_id, p.id AS project_id
         FROM (SELECT id, project_id FROM release_intents WHERE id > $1 ORDER BY id LIMIT $2) i
         LEFT JOIN projects p ON p.id = i.project_id
         LEFT JOIN organisations o ON o.name = p.organisation
         ORDER BY i.id",
    )
    .bind(after.unwrap_or_default())
    .bind(BATCH)
    .fetch_all(pool)
    .await?;
    let end = rows.last().map(|(intent, _, _)| *intent);
    let keys = rows
        .into_iter()
        .filter_map(|(intent_id, org_id, project_id)| {
            Some(IntentKey {
                intent_id,
                org_id: org_id?,
                project_id: project_id?,
            })
        })
        .collect();
    Ok((keys, end))
}

/// The runner holds its fenced write transaction; facts and actual notice heads
/// come from a separate consistent writer snapshot with a small connection budget.
pub(crate) async fn refresh(
    generation: i64,
    read_pool: &PgPool,
    write: &mut PgConnection,
    keys: impl IntoIterator<Item = IntentKey>,
) -> anyhow::Result<()> {
    let mut read = read_pool.begin().await?;
    sqlx::query("SET TRANSACTION ISOLATION LEVEL REPEATABLE READ READ ONLY")
        .execute(&mut *read)
        .await?;
    for key in keys {
        let position = source_head(&mut read, key.intent_id).await?;
        let source = read_source(&mut read, key).await?;
        if source.is_none() && position.is_none() {
            continue;
        }
        if version_already_seen(
            write,
            generation,
            key,
            position.map_or(0, |p| p.stream_version),
        )
        .await?
        {
            continue;
        }
        let (stages, steps) = if let Some(source) = source.as_ref().filter(|s| !s.detail_clipped) {
            let steps = read_steps(&mut read, key).await?;
            if steps.len() as i64 > MAX_STEPS || steps.iter().any(|step| step.retry_count > 16) {
                (None, Vec::new())
            } else {
                (Some(stage_facts(source)?), steps)
            }
        } else {
            (None, Vec::new())
        };
        write_snapshot(
            write,
            generation,
            key,
            position,
            source.as_ref(),
            stages.as_deref(),
            &steps,
        )
        .await?;
    }
    read.commit().await?;
    Ok(())
}

async fn read_source(
    conn: &mut PgConnection,
    key: IntentKey,
) -> sqlx::Result<Option<SourceIntent>> {
    sqlx::query_as(
        "SELECT i.artifact AS artifact_id, i.annotation_id, a.slug, i.status,
                i.created AS created_at, i.updated AS updated_at,
                CASE WHEN octet_length(i.stages::text) <= $4 THEN i.stages END AS stages,
                CASE WHEN octet_length(i.stage_states::text) <= $4 THEN i.stage_states END AS stage_states,
                coalesce(octet_length(i.stages::text),0) + coalesce(octet_length(i.stage_states::text),0) > $4 AS detail_clipped,
                EXISTS (SELECT FROM release_states rs WHERE rs.release_intent_id = i.id
                    AND rs.status IN ('QUEUED','ASSIGNED','RUNNING','VALIDATING')) OR
                coalesce(jsonb_path_exists(i.stage_states, '$.* ? (@.status == \"PENDING\" || @.status == \"ACTIVE\")'), false) AS active
         FROM release_intents i
         JOIN projects p ON p.id = i.project_id AND p.id = $2
         JOIN organisations o ON o.name = p.organisation AND o.id = $3
         LEFT JOIN annotations a ON a.id = i.annotation_id AND a.project_id = i.project_id AND a.artifact_id = i.artifact
         WHERE i.id = $1",
    )
    .bind(key.intent_id)
    .bind(key.project_id)
    .bind(key.org_id)
    .bind(DETAIL_JSON_MAX)
    .fetch_optional(conn)
    .await
}

/// Compare one authorised row at a matching source head. An older projection
/// is lag, not a content mismatch. Dynamic text, reasons and policy stay live.
pub(crate) async fn compare(
    pool: &PgPool,
    generation: i64,
    key: IntentKey,
) -> anyhow::Result<Option<bool>> {
    let mut tx = pool.begin().await?;
    sqlx::query("SET TRANSACTION ISOLATION LEVEL REPEATABLE READ READ ONLY")
        .execute(&mut *tx)
        .await?;
    let head = source_head(&mut tx, key.intent_id).await?;
    type Summary = (
        Option<Uuid>,
        Option<Uuid>,
        Option<String>,
        Option<String>,
        Option<DateTime<Utc>>,
        i64,
        bool,
        i32,
        i32,
    );
    let candidate: Option<Summary> = sqlx::query_as(
        "SELECT artifact_id, annotation_id, slug, status, created_at, stream_version, details_complete,
                stage_count, step_count
         FROM forest_release_intent_summary WHERE (org_id,generation,project_id,intent_id)=($1,$2,$3,$4)
           AND NOT tombstoned",
    ).bind(key.org_id).bind(generation).bind(key.project_id).bind(key.intent_id)
      .fetch_optional(&mut *tx).await?;
    let Some((artifact, annotation, slug, status, created, version, complete, stages, steps)) =
        candidate
    else {
        return Ok(None);
    };
    if version != head.map_or(0, |head| head.stream_version) {
        return Ok(None);
    }
    let Some(source) = read_source(&mut tx, key).await? else {
        return Ok(Some(false));
    };
    if artifact != Some(source.artifact_id)
        || annotation != Some(source.annotation_id)
        || slug != source.slug
        || status.as_deref() != Some(&source.status)
        || created != Some(source.created_at)
    {
        return Ok(Some(false));
    }
    if !complete || source.detail_clipped {
        return Ok(None);
    }
    let source_stages = stage_facts(&source)?;
    let source_steps = read_steps(&mut tx, key).await?;
    if stages as usize != source_stages.len() || steps as usize != source_steps.len() {
        return Ok(Some(false));
    }
    let projected_stages: Vec<(String, String, Option<String>)> = sqlx::query_as(
        "SELECT stage_id, status, approval_status FROM forest_release_stage
         WHERE (org_id,generation,project_id,intent_id)=($1,$2,$3,$4) ORDER BY stage_id",
    )
    .bind(key.org_id)
    .bind(generation)
    .bind(key.project_id)
    .bind(key.intent_id)
    .fetch_all(&mut *tx)
    .await?;
    let mut expected = source_stages
        .iter()
        .map(|stage| {
            let status = match stage.status {
                StageStatus::Pending => "PENDING",
                StageStatus::Active => "ACTIVE",
                StageStatus::Succeeded => "SUCCEEDED",
                StageStatus::Failed => "FAILED",
                StageStatus::Cancelled => "CANCELLED",
                StageStatus::Superseded => "SUPERSEDED",
                StageStatus::Skipped => "SKIPPED",
            };
            (
                stage.stage_id.as_str(),
                status,
                stage.approval_status.map(|status| status.as_str()),
            )
        })
        .collect::<Vec<_>>();
    expected.sort_unstable_by_key(|row| row.0);
    if projected_stages
        .iter()
        .map(|(id, status, approval)| (id.as_str(), status.as_str(), approval.as_deref()))
        .ne(expected)
    {
        return Ok(Some(false));
    }
    let projected_steps: Vec<(Uuid, String, i32)> = sqlx::query_as(
        "SELECT release_id, status, retry_count FROM forest_release_step
         WHERE (org_id,generation,project_id,intent_id)=($1,$2,$3,$4) ORDER BY release_id",
    )
    .bind(key.org_id)
    .bind(generation)
    .bind(key.project_id)
    .bind(key.intent_id)
    .fetch_all(&mut *tx)
    .await?;
    let mut expected = source_steps
        .iter()
        .map(|step| (step.release_id, step.status.as_str(), step.retry_count))
        .collect::<Vec<_>>();
    expected.sort_unstable_by_key(|row| row.0);
    Ok(Some(
        projected_steps
            .iter()
            .map(|(id, status, retry)| (*id, status.as_str(), *retry))
            .eq(expected),
    ))
}

async fn version_already_seen(
    write: &mut PgConnection,
    generation: i64,
    key: IntentKey,
    version: i64,
) -> sqlx::Result<bool> {
    sqlx::query_scalar(
        "SELECT EXISTS (SELECT FROM forest_release_intent_summary
            WHERE (org_id,generation,project_id,intent_id) = ($1,$2,$3,$4) AND stream_version >= $5)",
    )
    .bind(key.org_id).bind(generation).bind(key.project_id).bind(key.intent_id).bind(version)
    .fetch_one(write).await
}

async fn read_steps(conn: &mut PgConnection, key: IntentKey) -> sqlx::Result<Vec<StepFact>> {
    let mut steps: Vec<StepFact> = sqlx::query_as(
        "SELECT r.release_id, r.stage_id, r.destination_id, r.status, r.queued_at,
                r.assigned_at, r.started_at, r.completed_at, retry.count AS retry_count
         FROM (SELECT * FROM release_states WHERE release_intent_id = $1 AND project_id = $2 LIMIT $3) r
         CROSS JOIN LATERAL (
             SELECT count(*)::int AS count FROM (
                 SELECT FROM release_events WHERE release_id = r.release_id AND event_type = 'release.requeued' LIMIT 17
             ) e
         ) retry",
    )
    .bind(key.intent_id).bind(key.project_id).bind(MAX_STEPS + 1)
    .fetch_all(conn).await?;
    // The projection's CHECK constraint uses the plan/deploy status set.
    for step in &mut steps {
        if step.status == "VALIDATING" {
            step.status = "RUNNING".to_string();
        }
    }
    Ok(steps)
}

fn stage_facts(source: &SourceIntent) -> anyhow::Result<Vec<StageFact>> {
    let Some(stages) = source.stages.as_ref() else {
        return Ok(Vec::new());
    };
    let stages = PipelineStages::deserialize(stages).context("decode stage definitions")?;
    let mut states = match source.stage_states.as_ref() {
        Some(value) => StageStates::deserialize(value).context("decode stage states")?,
        None => StageStates::new(),
    };
    Ok(stages
        .into_iter()
        .map(|(stage_id, def)| {
            let state = states
                .remove(&stage_id)
                .unwrap_or_else(forest_domain::release_pipelines::StageState::pending);
            let (stage_type, environment, auto_approve, duration_seconds) = match def.config {
                StageConfig::Deploy { environment } => ("deploy", Some(environment), None, None),
                StageConfig::Wait { duration_seconds } => {
                    ("wait", None, None, Some(duration_seconds))
                }
                StageConfig::Plan {
                    environment,
                    auto_approve,
                    ..
                } => ("plan", Some(environment), Some(auto_approve), None),
                StageConfig::Gate { .. } => ("gate", None, None, None),
                StageConfig::Policy { .. } => ("policy", None, None, None),
            };
            StageFact {
                stage_id,
                stage_type,
                environment,
                depends_on: def.depends_on,
                status: state.status,
                approval_status: state.approval_status,
                queued_at: state.queued_at,
                started_at: state.started_at,
                completed_at: state.completed_at,
                wait_until: state.wait_until,
                gate_deadline: state.gate_deadline,
                gate_waiting_on: state.gate_waiting_on.unwrap_or_default(),
                auto_approve,
                duration_seconds,
                release_ids: state.release_ids.unwrap_or_default(),
            }
        })
        .collect())
}

async fn write_snapshot(
    conn: &mut PgConnection,
    generation: i64,
    key: IntentKey,
    position: Option<SourcePosition>,
    source: Option<&SourceIntent>,
    stages: Option<&[StageFact]>,
    steps: &[StepFact],
) -> anyhow::Result<()> {
    let accepted = sqlx::query(
        "INSERT INTO forest_release_intent_summary (
            org_id,generation,project_id,intent_id,annotation_id,artifact_id,slug,status,active,created_at,updated_at,
            stage_count,step_count,details_complete,stream_version,source_xid,source_position,tombstoned
         ) VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11,$12,$13,$14,$15,$16::text::xid8,$17,$18)
         ON CONFLICT (org_id,generation,project_id,intent_id) DO UPDATE SET
            annotation_id=excluded.annotation_id,artifact_id=excluded.artifact_id,slug=excluded.slug,
            status=excluded.status,active=excluded.active,created_at=excluded.created_at,updated_at=excluded.updated_at,
            stage_count=excluded.stage_count,step_count=excluded.step_count,details_complete=excluded.details_complete,
            stream_version=excluded.stream_version,source_xid=excluded.source_xid,source_position=excluded.source_position,
            tombstoned=excluded.tombstoned
         WHERE forest_release_intent_summary.stream_version < excluded.stream_version",
    )
    .bind(key.org_id).bind(generation).bind(key.project_id).bind(key.intent_id)
    .bind(source.map(|s| s.annotation_id)).bind(source.map(|s| s.artifact_id))
    .bind(source.and_then(|s| s.slug.as_deref())).bind(source.map(|s| &s.status))
    .bind(source.is_some_and(|s| s.active)).bind(source.map(|s| s.created_at)).bind(source.map(|s| s.updated_at))
    .bind(stages.map_or(0, |s| s.len() as i32)).bind(steps.len() as i32).bind(stages.is_some())
    .bind(position.map_or(0, |p| p.stream_version)).bind(position.map(|p| p.transaction_id.to_string()))
    .bind(position.map(|p| p.global_position)).bind(source.is_none())
    .execute(&mut *conn).await?.rows_affected() != 0;
    if !accepted {
        return Ok(());
    }

    sqlx::query("DELETE FROM forest_release_stage WHERE (org_id,generation,project_id,intent_id) = ($1,$2,$3,$4)")
        .bind(key.org_id).bind(generation).bind(key.project_id).bind(key.intent_id)
        .execute(&mut *conn).await?;
    sqlx::query("DELETE FROM forest_release_step WHERE (org_id,generation,project_id,intent_id) = ($1,$2,$3,$4)")
        .bind(key.org_id).bind(generation).bind(key.project_id).bind(key.intent_id)
        .execute(&mut *conn).await?;
    if let Some(stages) = stages.filter(|s| !s.is_empty()) {
        sqlx::query(
            "INSERT INTO forest_release_stage
             SELECT $1,$2,$3,$4,r.* FROM jsonb_to_recordset($5) AS r (
                stage_id text,stage_type text,environment text,depends_on text[],status text,approval_status text,
                queued_at timestamptz,started_at timestamptz,completed_at timestamptz,wait_until timestamptz,
                gate_deadline timestamptz,gate_waiting_on text[],auto_approve boolean,duration_seconds bigint,
                release_ids text[]
             )",
        )
        .bind(key.org_id).bind(generation).bind(key.project_id).bind(key.intent_id)
        .bind(sqlx::types::Json(stages)).execute(&mut *conn).await?;
    }
    if !steps.is_empty() {
        sqlx::query(
            "INSERT INTO forest_release_step
             SELECT $1,$2,$3,$4,r.* FROM jsonb_to_recordset($5) AS r (
                release_id uuid,stage_id text,destination_id uuid,status text,queued_at timestamptz,
                assigned_at timestamptz,started_at timestamptz,completed_at timestamptz,retry_count int
             )",
        )
        .bind(key.org_id).bind(generation).bind(key.project_id).bind(key.intent_id)
        .bind(sqlx::types::Json(steps)).execute(conn).await?;
    }
    Ok(())
}
