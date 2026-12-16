//! Reads and writes the bounded PR plan-preview annotation facts.

use std::collections::HashMap;

use anyhow::Context;
use sqlx::{PgConnection, PgPool};
use uuid::Uuid;

/// The annotation is fixed when the intent is created. Neither the current
/// pipeline nor a later plan result can change whether it was proposed.
pub async fn proposed(conn: &mut PgConnection, intent: Uuid) -> sqlx::Result<bool> {
    sqlx::query_scalar!(
        r#"SELECT EXISTS (
            SELECT FROM release_intents i
            LEFT JOIN artifacts ar ON ar.id = i.artifact
            LEFT JOIN artifacts sibling ON sibling.artifact_id = ar.artifact_id
            JOIN annotations a ON a.artifact_id = COALESCE(sibling.id, i.artifact)
            WHERE i.id = $1 AND a.metadata ? 'forest_pr_preview'
        ) AS "proposed!""#,
        intent
    )
    .fetch_one(conn)
    .await
}

/// Old uploads can already have both ordinary and proposed annotations.
/// Only the proposal itself may run. Check under the upload lock at admission
/// and again before dispatching work queued before the upgrade.
pub async fn conflicting_proposal(
    conn: &mut PgConnection,
    artifact: Uuid,
    annotation: Uuid,
) -> sqlx::Result<bool> {
    sqlx::query_scalar!(
        r#"SELECT EXISTS (
            SELECT FROM artifacts ar JOIN artifacts sibling USING (artifact_id)
            JOIN annotations a ON a.artifact_id = sibling.id
            WHERE ar.id = $1 AND a.id <> $2 AND a.metadata ? 'forest_pr_preview'
        ) AS "conflict!""#,
        artifact,
        annotation
    )
    .fetch_one(conn)
    .await
}

/// Serialize admission and annotation on the upload, not a public artifact alias.
pub async fn lock_upload(conn: &mut PgConnection, artifact: Uuid) -> sqlx::Result<Option<Uuid>> {
    sqlx::query_scalar!(
        r#"SELECT artifact_id AS "upload!" FROM (
             SELECT artifact_id, pg_advisory_xact_lock(hashtextextended('forest:upload:' || artifact_id::text, 0))
             FROM artifacts WHERE id = $1
         ) locked"#,
        artifact
    )
    .fetch_optional(conn)
    .await
}

/// Validate using a fresh snapshot after any competing writer commits.
pub async fn check_annotation(
    conn: &mut PgConnection,
    artifact: Uuid,
    proposed: bool,
) -> anyhow::Result<()> {
    let Some(upload) = lock_upload(conn, artifact).await? else {
        anyhow::ensure!(!proposed, "a proposed release requires an upload");
        return Ok(());
    };

    let conflict: bool = sqlx::query_scalar(
        "SELECT EXISTS (
            SELECT FROM artifacts ar JOIN annotations a ON a.artifact_id = ar.id
            WHERE ar.artifact_id = $1 AND ($2 OR a.metadata ? 'forest_pr_preview')
        )",
    )
    .bind(upload)
    .bind(proposed)
    .fetch_one(conn)
    .await?;
    anyhow::ensure!(!conflict, "a proposed upload cannot be reannotated");
    Ok(())
}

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

/// The same reserved, ingress-stripped fields as a preview, but bound to
/// the exact plan step. A retry must not inherit another attempt's display.
pub struct ReleasePlan {
    pub step: Uuid,
    /// None invalidates a previous lease's display even on a same-step retry.
    pub excerpt: Option<(String, String)>,
}

pub async fn record_release_plan(
    conn: &mut PgConnection,
    intent: Uuid,
    destination: Uuid,
    plan: &ReleasePlan,
) -> sqlx::Result<()> {
    sqlx::query(
        "UPDATE annotations a
         SET metadata = CASE WHEN $4::text IS NULL THEN
             a.metadata - 'forest_pr_plan_state' - 'forest_pr_plan_summary' - 'forest_pr_plan_diff'
         ELSE a.metadata || jsonb_build_object(
             'forest_pr_plan_state', 'release:' || r.release_id::text,
             'forest_pr_plan_summary', $4::text, 'forest_pr_plan_diff', $5::text) END
         FROM release_intents i
         JOIN release_states r ON r.release_intent_id = i.id AND r.project_id = i.project_id
         WHERE i.id = $1 AND r.destination_id = $2 AND r.release_id = $3 AND r.mode = 'plan'
           AND a.id = i.annotation_id AND a.project_id = i.project_id AND a.artifact_id = i.artifact
           AND NOT (a.metadata ? 'forest_pr_preview')",
    )
    .bind(intent)
    .bind(destination)
    .bind(plan.step)
    .bind(plan.excerpt.as_ref().map(|(summary, _)| summary))
    .bind(plan.excerpt.as_ref().map(|(_, diff)| diff))
    .execute(conn)
    .await?;
    Ok(())
}

pub async fn record_preview_ready<'a>(
    executor: impl sqlx::PgExecutor<'a>,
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
    .execute(executor)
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
    record_preview_failure_if_pending(pool, annotation_id, reason).await
}

pub async fn record_preview_failure_if_pending<'a>(
    executor: impl sqlx::PgExecutor<'a>,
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
    .execute(executor)
    .await?;
    Ok(result.rows_affected() > 0)
}

/// A project binding chooses either the legacy locator or the scoped one.
/// Neither a binding nor a state head is created for proposed releases.
pub async fn state_head(
    conn: &mut PgConnection,
    destination_id: Uuid,
    organisation: &str,
    name: &str,
    environment: &str,
    project: &str,
    legacy: &str,
    scoped: &str,
    content: bool,
) -> anyhow::Result<(i64, Option<String>)> {
    sqlx::query_as(
        "WITH scope AS MATERIALIZED (
           SELECT CASE WHEN b.destination = d.name THEN $4 ELSE $5 END AS state_id
           FROM destinations d JOIN terraform_state_bindings b ON b.state_id = $4
           WHERE d.id = $1 AND d.organisation = $2 AND d.name = $3
             AND d.organisation = b.organisation AND d.environment = $6
             AND d.metadata ->> 'forest_release_project_id' = $7
         )
         SELECT s.id, CASE WHEN $8 AND octet_length(s.content) <= $9 THEN s.content END
         FROM scope CROSS JOIN LATERAL (
           SELECT id, content FROM terraform_states WHERE state_id = scope.state_id
           ORDER BY id DESC LIMIT 1
         ) s",
    )
    .bind(destination_id)
    .bind(organisation)
    .bind(name)
    .bind(legacy)
    .bind(scoped)
    .bind(environment)
    .bind(project)
    .bind(content)
    .bind(16 * 1024 * 1024)
    .fetch_one(conn)
    .await
    .context("read the proposed plan's plaintext state head")
}
