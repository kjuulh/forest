use anyhow::Context;
use serde_json::Value;
use sqlx::PgExecutor;
use uuid::Uuid;

pub struct PipelineRecord {
    pub id: Uuid,
    pub project_id: Uuid,
    pub name: String,
    pub stages: Value,
    pub enabled: bool,
    pub created_at: chrono::DateTime<chrono::Utc>,
    pub updated_at: chrono::DateTime<chrono::Utc>,
}

pub async fn create<'e>(
    db: impl PgExecutor<'e>,
    project_id: Uuid,
    name: String,
    stages: Value,
) -> anyhow::Result<PipelineRecord> {
    sqlx::query_as!(
        PipelineRecord,
        r#"INSERT INTO release_pipelines (project_id, name, stages)
            VALUES ($1, $2, $3)
            RETURNING id, project_id, name, stages, enabled, created_at, updated_at"#,
        project_id,
        name,
        stages,
    )
    .fetch_one(db)
    .await
    .context("create release pipeline")
}

pub async fn update<'e>(
    db: impl PgExecutor<'e>,
    project_id: &Uuid,
    name: &str,
    enabled: Option<bool>,
    stages_json: Option<Value>,
) -> anyhow::Result<PipelineRecord> {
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
        enabled,
        stages_json,
    )
    .fetch_optional(db)
    .await
    .context("update release pipeline")?
    .context("release pipeline not found")?;

    Ok(rec)
}

pub async fn delete<'e>(
    db: impl PgExecutor<'e>,
    project_id: &Uuid,
    name: &str,
) -> anyhow::Result<()> {
    let res = sqlx::query!(
        "DELETE FROM release_pipelines WHERE project_id = $1 AND name = $2",
        project_id,
        name,
    )
    .execute(db)
    .await
    .context("delete release pipeline")?;

    if res.rows_affected() != 1 {
        anyhow::bail!("release pipeline not found");
    }

    Ok(())
}
