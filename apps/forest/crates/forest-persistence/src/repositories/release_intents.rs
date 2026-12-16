use forest_domain::direct_route::ReleaseRefused;
use serde_json::Value;
use sqlx::{PgExecutor, PgPool};
use uuid::Uuid;

pub async fn annotation(
    db: &PgPool,
    artifact: Uuid,
) -> anyhow::Result<(Uuid, Uuid, Value, Option<String>)> {
    sqlx::query_as("SELECT id, project_id, metadata, source->>'source_type' FROM annotations WHERE artifact_id = $1")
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

/// The caller holds the project's row lock across lookup and insert. A
/// redelivery can change display fields but not the recorded source revision.
/// PR lifecycle events may request another proposal of the same revision.
pub async fn previous_revision(
    conn: &mut sqlx::PgConnection,
    project: Uuid,
    source: &str,
    reference: &Value,
    number: Option<&str>,
    refresh_event: Option<&str>,
) -> sqlx::Result<Option<String>> {
    sqlx::query_scalar(
        "SELECT slug FROM annotations
         WHERE project_id = $1 AND source->>'source_type' = $2
           AND ($5::text IS NOT NULL OR ref->>'commit_sha' = $3->>'commit_sha')
           AND ref->>'commit_branch' = $3->>'commit_branch'
           AND lower(ref->>'repo_url') = lower($3->>'repo_url')
           AND metadata->>'forest_pr_number' IS NOT DISTINCT FROM $4
           AND (CASE WHEN $2 = 'github_pull_request' THEN metadata->>'forest_pr_event_fingerprint' END)
               IS NOT DISTINCT FROM $5
         ORDER BY created LIMIT 1",
    )
    .bind(project)
    .bind(source)
    .bind(reference)
    .bind(number)
    .bind(refresh_event)
    .fetch_optional(conn)
    .await
}

/// A retried trigger can race the first request or arrive after completion.
/// Call under the same upload lock used to create the intent.
pub async fn triggered_pipeline(
    conn: &mut sqlx::PgConnection,
    annotation: Uuid,
) -> sqlx::Result<Option<Uuid>> {
    sqlx::query_scalar(
        "SELECT id FROM release_intents WHERE annotation_id = $1 AND stages IS NOT NULL LIMIT 1",
    )
    .bind(annotation)
    .fetch_optional(conn)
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

#[derive(sqlx::FromRow)]
pub struct Execution {
    pub branch: Option<String>,
    pub proposed: bool,
    pub source_codec: Option<String>,
}

/// Dispatch and staging read the same frozen annotation. A different annotation
/// of a proposed upload cannot turn it into ordinary work.
pub async fn execution(db: &PgPool, release: Uuid, artifact: Uuid) -> anyhow::Result<Execution> {
    let execution = sqlx::query_as(
        "SELECT a.ref->>'commit_branch' AS branch, a.metadata ? 'forest_pr_preview' AS proposed,
                a.metadata->>'forest_source_asset_codec' AS source_codec
         FROM release_states r
         JOIN release_intents i ON i.id = r.release_intent_id
         JOIN annotations a ON a.id = i.annotation_id
         JOIN destinations d ON d.id = r.destination_id
         WHERE r.release_id = $1 AND r.artifact_id = $2 AND i.artifact = $2
           AND (NOT (d.metadata ? 'forest_github_source') OR
                (a.actor_type = 'service_account' AND i.actor_type = 'service_account'))
           AND r.project_id = i.project_id AND a.project_id = i.project_id
           AND a.artifact_id = i.artifact
           AND (NOT (a.metadata ? 'forest_pr_preview') OR r.mode = 'plan')
           AND NOT EXISTS (
             SELECT FROM artifacts original JOIN artifacts sibling USING (artifact_id)
             JOIN annotations other ON other.artifact_id = sibling.id
             WHERE original.id = i.artifact AND other.id <> a.id
               AND other.metadata ? 'forest_pr_preview'
         )",
    )
    .bind(release)
    .bind(artifact)
    .fetch_optional(db)
    .await?;
    execution.ok_or_else(|| ReleaseRefused("release cannot execute this annotation").into())
}

/// All destination releases in the plan stage, including any that did not
/// opt in. A missing destination record is not an opt-in.
pub async fn merge_approval_candidates(
    db: &PgPool,
    intent_id: Uuid,
    stage_id: &str,
    metadata_key: &str,
    policy: &str,
) -> sqlx::Result<Vec<(Uuid, Uuid, bool)>> {
    sqlx::query_as(
        "SELECT rs.release_id, rs.destination_id,
                COALESCE(d.type_organisation = 'forest' AND d.type_name = 'terraform'
                         AND d.type_version = 1 AND d.metadata ? $3
                         AND d.metadata ->> $4 = $5, false)
         FROM release_states rs LEFT JOIN destinations d ON d.id = rs.destination_id
         WHERE rs.release_intent_id = $1 AND rs.stage_id = $2",
    )
    .bind(intent_id)
    .bind(stage_id)
    .bind(forest_domain::pr_preview::GITHUB_SOURCE)
    .bind(metadata_key)
    .bind(policy)
    .fetch_all(db)
    .await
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
