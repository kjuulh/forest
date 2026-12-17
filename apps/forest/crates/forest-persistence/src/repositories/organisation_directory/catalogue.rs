use sqlx::PgExecutor;
use uuid::Uuid;

use super::{OrganisationRow, OrganisationWithRoleRow};
use crate::repositories::error::DbError;

pub(super) async fn create_organisation(
    db: impl PgExecutor<'_>,
    id: Uuid,
    name: &str,
) -> Result<OrganisationRow, DbError> {
    let row = sqlx::query_as!(
        OrganisationRow,
        r#"
            INSERT INTO organisations (id, name)
            VALUES ($1, $2)
            RETURNING id, name, created_at, updated_at
            "#,
        id,
        name,
    )
    .fetch_one(db)
    .await?;

    Ok(row)
}

pub(super) async fn get_organisation(
    db: impl PgExecutor<'_>,
    id: Uuid,
) -> anyhow::Result<Option<OrganisationRow>> {
    let row = sqlx::query_as!(
        OrganisationRow,
        r#"
            SELECT id, name, created_at, updated_at
            FROM organisations
            WHERE id = $1
            "#,
        id,
    )
    .fetch_optional(db)
    .await?;

    Ok(row)
}

pub(super) async fn get_organisation_by_name(
    db: impl PgExecutor<'_>,
    name: &str,
) -> anyhow::Result<Option<OrganisationRow>> {
    let row = sqlx::query_as!(
        OrganisationRow,
        r#"
            SELECT id, name, created_at, updated_at
            FROM organisations
            WHERE name = $1
            "#,
        name,
    )
    .fetch_optional(db)
    .await?;

    Ok(row)
}

pub(super) async fn search_organisations(
    db: impl PgExecutor<'_>,
    query: &str,
    limit: i64,
    offset: i64,
) -> anyhow::Result<Vec<OrganisationRow>> {
    let pattern = format!("%{query}%");
    let rows = sqlx::query_as!(
        OrganisationRow,
        r#"
            SELECT id, name, created_at, updated_at
            FROM organisations
            WHERE name ILIKE $1
            ORDER BY name ASC
            LIMIT $2 OFFSET $3
            "#,
        pattern,
        limit,
        offset,
    )
    .fetch_all(db)
    .await?;

    Ok(rows)
}

pub(super) async fn count_organisations_search(
    db: impl PgExecutor<'_>,
    query: &str,
) -> anyhow::Result<i64> {
    let pattern = format!("%{query}%");
    let row = sqlx::query_scalar!(
        r#"SELECT count(*) FROM organisations WHERE name ILIKE $1"#,
        pattern,
    )
    .fetch_one(db)
    .await?;

    Ok(row.unwrap_or(0))
}

pub(super) async fn list_organisations_by_user(
    db: impl PgExecutor<'_>,
    user_id: Uuid,
    role_filter: Option<&str>,
) -> anyhow::Result<Vec<OrganisationWithRoleRow>> {
    let rows = sqlx::query_as!(
        OrganisationWithRoleRow,
        r#"
            SELECT o.id, o.name, o.created_at, o.updated_at, om.role
            FROM organisations o
            JOIN organisation_members om ON om.organisation_id = o.id
            WHERE om.user_id = $1
              AND ($2::text IS NULL OR om.role = $2)
            ORDER BY o.name ASC
            "#,
        user_id,
        role_filter,
    )
    .fetch_all(db)
    .await?;

    Ok(rows)
}
