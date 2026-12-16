//! Reads and writes the bounded PR plan-preview annotation facts.

use std::collections::HashMap;

use sqlx::PgPool;
use uuid::Uuid;

pub async fn release_preview_metadata(
    pool: &PgPool,
    release_intent_id: Uuid,
    artifact_id: Uuid,
    project_id: Uuid,
) -> anyhow::Result<Option<(Uuid, HashMap<String, String>)>> {
    let row: Option<(Uuid, serde_json::Value)> = sqlx::query_as(
        "SELECT a.id, a.metadata
         FROM release_intents i
         JOIN annotations a
           ON a.id = i.annotation_id
          AND a.artifact_id = i.artifact
          AND a.project_id = i.project_id
         WHERE i.id = $1 AND i.project_id = $2 AND i.artifact = $3",
    )
    .bind(release_intent_id)
    .bind(project_id)
    .bind(artifact_id)
    .fetch_optional(pool)
    .await?;
    let Some((id, value)) = row else {
        return Ok(None);
    };
    let metadata: HashMap<String, String> = serde_json::from_value(value)?;
    Ok(Some((id, metadata)))
}

pub async fn annotation_preview_metadata(
    pool: &PgPool,
    annotation_id: Uuid,
) -> anyhow::Result<Option<HashMap<String, String>>> {
    let value: Option<serde_json::Value> =
        sqlx::query_scalar("SELECT metadata FROM annotations WHERE id = $1")
            .bind(annotation_id)
            .fetch_optional(pool)
            .await?;
    value
        .map(|value| serde_json::from_value(value).map_err(anyhow::Error::from))
        .transpose()
}

pub async fn set_preview_plan_ready(
    pool: &PgPool,
    annotation_id: Uuid,
    summary_json: &str,
    diff_json: &str,
) -> anyhow::Result<()> {
    sqlx::query(
        "UPDATE annotations
         SET metadata = (metadata - 'forest_pr_plan_failure')
             || jsonb_build_object(
                    'forest_pr_plan_state', 'ready',
                    'forest_pr_plan_summary', $2,
                    'forest_pr_plan_diff', $3
                )
         WHERE id = $1",
    )
    .bind(annotation_id)
    .bind(summary_json)
    .bind(diff_json)
    .execute(pool)
    .await?;
    Ok(())
}

pub async fn set_preview_plan_failed(
    pool: &PgPool,
    annotation_id: Uuid,
    reason: &str,
) -> anyhow::Result<()> {
    sqlx::query(
        "UPDATE annotations
         SET metadata = (metadata - 'forest_pr_plan_summary' - 'forest_pr_plan_diff')
             || jsonb_build_object(
                    'forest_pr_plan_state', 'failed',
                    'forest_pr_plan_failure', $2
                )
         WHERE id = $1",
    )
    .bind(annotation_id)
    .bind(reason)
    .execute(pool)
    .await?;
    Ok(())
}

/// Record a terminal failure only while no plan result has been stored.
/// Returns false when the destination already recorded or published a result.
pub async fn fail_preview_plan_if_pending(
    pool: &PgPool,
    annotation_id: Uuid,
    reason: &str,
) -> anyhow::Result<bool> {
    let result = sqlx::query(
        "UPDATE annotations
         SET metadata = (metadata - 'forest_pr_plan_summary' - 'forest_pr_plan_diff')
             || jsonb_build_object(
                    'forest_pr_plan_state', 'failed',
                    'forest_pr_plan_failure', $2
                )
         WHERE id = $1
           AND metadata ? 'forest_pr_preview'
           AND NOT (metadata ? 'forest_pr_plan_state')",
    )
    .bind(annotation_id)
    .bind(reason)
    .execute(pool)
    .await?;
    Ok(result.rows_affected() > 0)
}
