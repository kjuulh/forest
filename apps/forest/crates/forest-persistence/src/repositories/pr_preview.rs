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
    environment: &str,
    destination: &str,
    summary_json: &str,
    diff_json: &str,
) -> sqlx::Result<()> {
    record_preview_result(
        executor,
        annotation_id,
        environment,
        destination,
        serde_json::json!({"state": "ready", "summary": summary_json, "diff": diff_json}),
        false,
    )
    .await?;
    Ok(())
}

/// A terminal failure must not overwrite this destination's published plan.
pub async fn record_preview_failure_if_pending<'a>(
    executor: impl sqlx::PgExecutor<'a>,
    annotation_id: Uuid,
    environment: &str,
    destination: &str,
    reason: &str,
) -> sqlx::Result<bool> {
    record_preview_result(
        executor,
        annotation_id,
        environment,
        destination,
        serde_json::json!({"state": "failed", "failure": reason}),
        true,
    )
    .await
}

async fn record_preview_result<'a>(
    executor: impl sqlx::PgExecutor<'a>,
    annotation_id: Uuid,
    environment: &str,
    destination: &str,
    outcome: serde_json::Value,
    pending_only: bool,
) -> sqlx::Result<bool> {
    // Metadata values are strings on the wire. Merge on the locked annotation
    // row so concurrent destinations cannot overwrite one another's outcomes.
    let result = sqlx::query(
        "UPDATE annotations
         SET metadata = (metadata - 'forest_pr_plan_state' - 'forest_pr_plan_summary'
                                  - 'forest_pr_plan_diff' - 'forest_pr_plan_failure')
             || jsonb_strip_nulls(jsonb_build_object(
                    'forest_pr_plan_state', $4::jsonb->>'state',
                    'forest_pr_plan_summary', $4::jsonb->>'summary',
                    'forest_pr_plan_diff', $4::jsonb->>'diff',
                    'forest_pr_plan_failure', $4::jsonb->>'failure',
                    'forest_pr_plan_results', jsonb_set(
                        COALESCE((metadata->>'forest_pr_plan_results')::jsonb, '{}'),
                        ARRAY[$2::text],
                        COALESCE((metadata->>'forest_pr_plan_results')::jsonb->$2::text, '{}')
                            || jsonb_build_object($3::text, $4::jsonb)
                    )::text
                ))
         WHERE id = $1 AND metadata ? 'forest_pr_preview'
           AND (NOT $5::boolean OR CASE WHEN metadata ? 'forest_pr_plan_results'
                THEN (metadata->>'forest_pr_plan_results')::jsonb #> ARRAY[$2::text, $3::text] IS NULL
                ELSE NOT (metadata ? 'forest_pr_plan_state') END)",
    )
    .bind(annotation_id)
    .bind(environment)
    .bind(destination)
    .bind(outcome)
    .bind(pending_only)
    .execute(executor)
    .await?;
    Ok(result.rows_affected() > 0)
}

/// Recheck legacy ownership in the head read: the read-only locator may have
/// been resolved before another destination claimed the legacy state.
pub async fn state_head(
    conn: &mut PgConnection,
    destination_id: Uuid,
    organisation: &str,
    name: &str,
    environment: &str,
    project: &str,
    state_id: &str,
    legacy: &str,
    content: bool,
) -> anyhow::Result<(Option<i64>, Option<String>)> {
    sqlx::query_as(
        "SELECT s.id, s.content
         FROM destinations d
         LEFT JOIN terraform_state_bindings b ON b.state_id = $7
         LEFT JOIN LATERAL (
           SELECT id, CASE WHEN $8 AND octet_length(content) <= $9 THEN content END AS content
           FROM terraform_states WHERE state_id = $6 ORDER BY id DESC LIMIT 1
         ) s ON true
         WHERE d.id = $1 AND d.organisation = $2 AND d.name = $3
           AND d.environment = $4
           AND (d.metadata->>'forest_release_project_id' = $5
                OR NOT (d.metadata ? 'forest_release_project_id' OR d.metadata ? 'forest_github_source'))
           AND (b.organisation IS NULL OR b.organisation = d.organisation)
           AND (($6 = $7) = (b.destination IS NULL OR b.destination = d.name))",
    )
    .bind(destination_id)
    .bind(organisation)
    .bind(name)
    .bind(environment)
    .bind(project)
    .bind(state_id)
    .bind(legacy)
    .bind(content)
    .bind(16 * 1024 * 1024)
    .fetch_one(conn)
    .await
    .context("read the proposed plan's plaintext state head")
}
