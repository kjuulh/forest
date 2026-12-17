use anyhow::{Context, Result};
use sqlx::{PgPool, Row};
use uuid::Uuid;

use super::SummaryRow;

pub(super) async fn search_components(
    db: &PgPool,
    query: &str,
    organisation_filter: &str,
    limit: i64,
    offset: i64,
    see_all: bool,
    member_orgs: &[String],
) -> Result<(Vec<SummaryRow>, i32)> {
    let is_search = !query.is_empty();
    let is_org_filter = !organisation_filter.is_empty();
    let search_pattern = format!("%{query}%");

    let rows = sqlx::query(
        "SELECT c.organisation, c.name, c.version, c.kind, c.shape, c.created, c.updated,
                    COALESCE((SELECT cm.manifest_json::text FROM component_manifests cm WHERE cm.component_id = c.id LIMIT 1), '') as manifest_json,
                    (SELECT count(*) FROM components c2 WHERE c2.organisation = c.organisation AND c2.name = c.name) as version_count,
                    CASE WHEN EXISTS (SELECT 1 FROM organisations o WHERE o.name = c.organisation AND o.visibility = 'public') THEN 'public'
                         ELSE COALESCE((SELECT p.visibility FROM projects p WHERE p.organisation = c.organisation AND p.project = c.name LIMIT 1), 'private') END as visibility
             FROM components c
             WHERE ($1 = false OR c.name ILIKE $2 OR c.organisation ILIKE $2)
               AND ($3 = false OR c.organisation = $4)
               AND ($7 = true OR c.organisation = ANY($8) OR EXISTS (
                   SELECT 1 FROM projects p
                   WHERE p.organisation = c.organisation AND p.project = c.name
                     AND p.visibility = 'public'
               ) OR EXISTS (
                   SELECT 1 FROM organisations o
                   WHERE o.name = c.organisation AND o.visibility = 'public'
               ))
             ORDER BY c.updated DESC
             LIMIT $5 OFFSET $6",
    )
    .bind(is_search)
    .bind(&search_pattern)
    .bind(is_org_filter)
    .bind(organisation_filter)
    .bind(limit)
    .bind(offset)
    .bind(see_all)
    .bind(member_orgs)
    .fetch_all(db)
    .await
    .context("search components")?;

    let total: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM components c
             WHERE ($1 = false OR c.name ILIKE $2 OR c.organisation ILIKE $2)
               AND ($3 = false OR c.organisation = $4)
               AND ($5 = true OR c.organisation = ANY($6) OR EXISTS (
                   SELECT 1 FROM projects p
                   WHERE p.organisation = c.organisation AND p.project = c.name
                     AND p.visibility = 'public'
               ) OR EXISTS (
                   SELECT 1 FROM organisations o
                   WHERE o.name = c.organisation AND o.visibility = 'public'
               ))",
    )
    .bind(is_search)
    .bind(&search_pattern)
    .bind(is_org_filter)
    .bind(organisation_filter)
    .bind(see_all)
    .bind(member_orgs)
    .fetch_one(db)
    .await
    .unwrap_or(0);

    let summaries = rows
        .into_iter()
        .map(|r| SummaryRow {
            organisation: r.get("organisation"),
            name: r.get("name"),
            version: r.get("version"),
            kind: r.get("kind"),
            shape: r.get("shape"),
            manifest_json: r.get("manifest_json"),
            created: r.get("created"),
            updated: r.get("updated"),
            version_count: r.get("version_count"),
            visibility: r.get("visibility"),
        })
        .collect();

    Ok((summaries, total as i32))
}

pub(super) async fn user_member_orgs(db: &PgPool, user_id: Uuid) -> Vec<String> {
    sqlx::query_scalar::<_, String>(
        "SELECT o.name FROM organisations o
                     JOIN organisation_members om ON om.organisation_id = o.id
                     WHERE om.user_id = $1",
    )
    .bind(user_id)
    .fetch_all(db)
    .await
    .unwrap_or_default()
}

pub(super) async fn app_member_orgs(db: &PgPool, organisation_id: Uuid) -> Vec<String> {
    sqlx::query_scalar::<_, String>("SELECT name FROM organisations WHERE id = $1")
        .bind(organisation_id)
        .fetch_all(db)
        .await
        .unwrap_or_default()
}
