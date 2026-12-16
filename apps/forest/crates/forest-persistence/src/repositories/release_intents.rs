use forest_domain::direct_route::ReleaseRefused;
use serde_json::Value;
use sqlx::{PgExecutor, PgPool};
use uuid::Uuid;

pub async fn annotation(db: &PgPool, artifact: Uuid) -> anyhow::Result<(Uuid, Uuid, Value)> {
    sqlx::query_as("SELECT id, project_id, metadata FROM annotations WHERE artifact_id = $1")
        .bind(artifact)
        .fetch_optional(db)
        .await?
        .ok_or_else(|| ReleaseRefused("missing release annotation").into())
}

/// Reads unresolved old-lane work and enrolled state without changing the
/// migration ledger that the previous Forest image needs on rollback.
pub async fn native_lane_blockers(db: &PgPool) -> sqlx::Result<(bool, bool)> {
    sqlx::query_as(include_str!("retired_terraform_lane.sql"))
        .fetch_one(db)
        .await
}

/// Retired lane uploads remain non-promotable after their intents end. Public
/// artifact IDs may alias an upload; only the new upload path starts fresh.
pub async fn require_replayable<'e>(db: impl PgExecutor<'e>, artifact: Uuid) -> anyhow::Result<()> {
    let retired: bool = sqlx::query_scalar(
        "SELECT EXISTS (
            SELECT FROM release_intents i
            WHERE i.artifact IN (
                SELECT $1::uuid
                UNION ALL
                SELECT sibling.id FROM artifacts sibling
                WHERE sibling.artifact_id = (SELECT artifact_id FROM artifacts WHERE id = $1)
            )
              AND jsonb_path_exists(
                  i.stages, '$.* ? (exists(@.native_receipt) || exists(@.native_intake) || exists(@.native_proposal))'
              )
         )",
    )
    .bind(artifact)
    .fetch_one(db)
    .await?;
    if retired {
        return Err(ReleaseRefused("retired Terraform release uploads cannot be replayed").into());
    }
    Ok(())
}

/// Read the frozen annotation for a job without GitHub authority. A proposal
/// (including a historical preview marker) cannot become ordinary work.
pub async fn ordinary_execution_branch(
    db: &PgPool,
    release: Uuid,
    artifact: Uuid,
) -> anyhow::Result<Option<String>> {
    let (branch, proposed): (Option<String>, bool) = sqlx::query_as(
        "SELECT a.ref->>'commit_branch', (a.metadata ? 'forest_pr_preview') OR EXISTS (
             SELECT FROM artifacts original JOIN artifacts sibling USING (artifact_id)
             JOIN annotations other ON other.artifact_id = sibling.id
             WHERE original.id = i.artifact AND other.metadata ? 'forest_pr_preview'
         )
         FROM release_states r
         JOIN release_intents i ON i.id = r.release_intent_id
         JOIN annotations a ON a.id = i.annotation_id
         WHERE r.release_id = $1 AND r.artifact_id = $2 AND i.artifact = $2
           AND r.project_id = i.project_id",
    )
    .bind(release)
    .bind(artifact)
    .fetch_one(db)
    .await?;
    if proposed {
        return Err(ReleaseRefused("pull request preview has no GitHub release authority").into());
    }
    Ok(branch)
}

pub async fn policy_inputs(
    db: &PgPool,
    project: Uuid,
    intent: Uuid,
) -> sqlx::Result<(Option<String>, Uuid)> {
    sqlx::query_as(
        "SELECT a.ref->>'commit_branch', i.artifact
         FROM release_intents i JOIN annotations a ON a.id = i.annotation_id
         WHERE i.project_id = $1 AND i.id = $2",
    )
    .bind(project)
    .bind(intent)
    .fetch_one(db)
    .await
}
