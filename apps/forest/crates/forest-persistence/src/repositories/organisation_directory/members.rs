use sqlx::PgExecutor;
use uuid::Uuid;

use super::{OrganisationMemberRow, OrganisationMemberWithUsernameRow};
use crate::repositories::error::DbError;

pub(super) async fn add_member(
    db: impl PgExecutor<'_>,
    organisation_id: Uuid,
    user_id: Uuid,
    role: &str,
) -> Result<OrganisationMemberRow, DbError> {
    let row = sqlx::query_as!(
        OrganisationMemberRow,
        r#"
            INSERT INTO organisation_members (organisation_id, user_id, role)
            VALUES ($1, $2, $3)
            RETURNING organisation_id, user_id, role, created_at, updated_at
            "#,
        organisation_id,
        user_id,
        role,
    )
    .fetch_one(db)
    .await?;

    Ok(row)
}

pub(super) async fn get_member(
    db: impl PgExecutor<'_>,
    organisation_id: Uuid,
    user_id: Uuid,
) -> anyhow::Result<Option<OrganisationMemberRow>> {
    let row = sqlx::query_as!(
        OrganisationMemberRow,
        r#"
            SELECT organisation_id, user_id, role, created_at, updated_at
            FROM organisation_members
            WHERE organisation_id = $1 AND user_id = $2
            "#,
        organisation_id,
        user_id,
    )
    .fetch_optional(db)
    .await?;

    Ok(row)
}

pub(super) async fn get_member_with_username(
    db: impl PgExecutor<'_>,
    organisation_id: Uuid,
    user_id: Uuid,
) -> anyhow::Result<Option<OrganisationMemberWithUsernameRow>> {
    let row = sqlx::query_as!(
        OrganisationMemberWithUsernameRow,
        r#"
            SELECT om.organisation_id, om.user_id, u.username, om.role, om.created_at, om.updated_at
            FROM organisation_members om
            JOIN users u ON u.id = om.user_id
            WHERE om.organisation_id = $1 AND om.user_id = $2
            "#,
        organisation_id,
        user_id,
    )
    .fetch_optional(db)
    .await?;

    Ok(row)
}

pub(super) async fn remove_member(
    db: impl PgExecutor<'_>,
    organisation_id: Uuid,
    user_id: Uuid,
) -> Result<(), DbError> {
    sqlx::query!(
        "DELETE FROM organisation_members WHERE organisation_id = $1 AND user_id = $2",
        organisation_id,
        user_id,
    )
    .execute(db)
    .await?;

    Ok(())
}

pub(super) async fn update_member_role(
    db: impl PgExecutor<'_>,
    organisation_id: Uuid,
    user_id: Uuid,
    role: &str,
) -> Result<OrganisationMemberRow, DbError> {
    let row = sqlx::query_as!(
        OrganisationMemberRow,
        r#"
            UPDATE organisation_members
            SET role = $3, updated_at = now()
            WHERE organisation_id = $1 AND user_id = $2
            RETURNING organisation_id, user_id, role, created_at, updated_at
            "#,
        organisation_id,
        user_id,
        role,
    )
    .fetch_one(db)
    .await?;

    Ok(row)
}

pub(super) async fn list_members(
    db: impl PgExecutor<'_>,
    organisation_id: Uuid,
    limit: i64,
    offset: i64,
) -> anyhow::Result<Vec<OrganisationMemberWithUsernameRow>> {
    let rows = sqlx::query_as!(
        OrganisationMemberWithUsernameRow,
        r#"
            SELECT om.organisation_id, om.user_id, u.username, om.role, om.created_at, om.updated_at
            FROM organisation_members om
            JOIN users u ON u.id = om.user_id
            WHERE om.organisation_id = $1
            ORDER BY om.created_at ASC
            LIMIT $2 OFFSET $3
            "#,
        organisation_id,
        limit,
        offset,
    )
    .fetch_all(db)
    .await?;

    Ok(rows)
}

pub(super) async fn count_members(
    db: impl PgExecutor<'_>,
    organisation_id: Uuid,
) -> anyhow::Result<i64> {
    let row = sqlx::query_scalar!(
        r#"SELECT count(*) FROM organisation_members WHERE organisation_id = $1"#,
        organisation_id,
    )
    .fetch_one(db)
    .await?;

    Ok(row.unwrap_or(0))
}
