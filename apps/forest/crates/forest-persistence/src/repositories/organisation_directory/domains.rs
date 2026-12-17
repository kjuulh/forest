use sqlx::PgExecutor;
use uuid::Uuid;

use super::AllowedDomainRow;
use crate::repositories::error::DbError;

pub(super) async fn add_allowed_domain(
    db: impl PgExecutor<'_>,
    organisation_id: Uuid,
    domain: &str,
    policy: &str,
    dns_verification_token: &str,
    created_by: Uuid,
) -> Result<AllowedDomainRow, DbError> {
    let row = sqlx::query_as!(
        AllowedDomainRow,
        r#"
            INSERT INTO organisation_allowed_domains
                (organisation_id, domain, policy, dns_verification_token, created_by)
            VALUES ($1, $2, $3, $4, $5)
            RETURNING organisation_id, domain, policy, dns_verification_token,
                      dns_verified_at, created_at, created_by
            "#,
        organisation_id,
        domain,
        policy,
        dns_verification_token,
        created_by,
    )
    .fetch_one(db)
    .await?;

    Ok(row)
}

pub(super) async fn list_allowed_domains(
    db: impl PgExecutor<'_>,
    organisation_id: Uuid,
) -> anyhow::Result<Vec<AllowedDomainRow>> {
    let rows = sqlx::query_as!(
        AllowedDomainRow,
        r#"
            SELECT organisation_id, domain, policy, dns_verification_token,
                   dns_verified_at, created_at, created_by
            FROM organisation_allowed_domains
            WHERE organisation_id = $1
            ORDER BY domain ASC
            "#,
        organisation_id,
    )
    .fetch_all(db)
    .await?;

    Ok(rows)
}

pub(super) async fn get_allowed_domain(
    db: impl PgExecutor<'_>,
    organisation_id: Uuid,
    domain: &str,
) -> anyhow::Result<Option<AllowedDomainRow>> {
    let row = sqlx::query_as!(
        AllowedDomainRow,
        r#"
            SELECT organisation_id, domain, policy, dns_verification_token,
                   dns_verified_at, created_at, created_by
            FROM organisation_allowed_domains
            WHERE organisation_id = $1 AND domain = $2
            "#,
        organisation_id,
        domain,
    )
    .fetch_optional(db)
    .await?;

    Ok(row)
}

pub(super) async fn mark_dns_verified(
    db: impl PgExecutor<'_>,
    organisation_id: Uuid,
    domain: &str,
) -> Result<bool, DbError> {
    let res = sqlx::query!(
        r#"
            UPDATE organisation_allowed_domains
            SET dns_verified_at = now()
            WHERE organisation_id = $1
              AND domain = $2
              AND dns_verified_at IS NULL
            "#,
        organisation_id,
        domain,
    )
    .execute(db)
    .await?;

    Ok(res.rows_affected() > 0)
}

pub(super) async fn remove_allowed_domain(
    db: impl PgExecutor<'_>,
    organisation_id: Uuid,
    domain: &str,
) -> Result<bool, DbError> {
    let res = sqlx::query!(
        "DELETE FROM organisation_allowed_domains
             WHERE organisation_id = $1 AND domain = $2",
        organisation_id,
        domain,
    )
    .execute(db)
    .await?;

    Ok(res.rows_affected() > 0)
}
