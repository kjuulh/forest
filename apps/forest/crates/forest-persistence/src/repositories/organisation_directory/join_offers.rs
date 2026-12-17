use sqlx::PgExecutor;
use uuid::Uuid;

use super::{AcceptJoinOfferError, AcceptedJoinOffer, JoinOfferRow, members};

pub(super) async fn list_join_offers(
    db: impl PgExecutor<'_>,
    user_id: Uuid,
) -> anyhow::Result<Vec<JoinOfferRow>> {
    let rows = sqlx::query_as!(
        JoinOfferRow,
        r#"
            SELECT DISTINCT ON (o.id)
                   o.id   AS organisation_id,
                   o.name AS organisation_name,
                   oad.domain AS matched_domain
            FROM organisation_allowed_domains oad
            JOIN organisations o ON o.id = oad.organisation_id
            JOIN user_emails ue
              ON LOWER(substring(ue.email from '@([^@]+)$')) = oad.domain
            WHERE ue.user_id = $1
              AND ue.verified = TRUE
              AND oad.policy <> 'manual_only'
              AND oad.dns_verified_at IS NOT NULL
              AND NOT EXISTS (
                  SELECT 1 FROM organisation_members om
                  WHERE om.organisation_id = oad.organisation_id
                    AND om.user_id = $1
              )
            ORDER BY o.id, oad.domain ASC
            "#,
        user_id,
    )
    .fetch_all(db)
    .await?;

    Ok(rows)
}

pub(super) async fn find_join_offer(
    db: impl PgExecutor<'_>,
    user_id: Uuid,
    organisation_id: Uuid,
) -> anyhow::Result<Option<JoinOfferRow>> {
    let row = sqlx::query_as!(
        JoinOfferRow,
        r#"
            SELECT o.id   AS organisation_id,
                   o.name AS organisation_name,
                   oad.domain AS matched_domain
            FROM organisation_allowed_domains oad
            JOIN organisations o ON o.id = oad.organisation_id
            JOIN user_emails ue
              ON LOWER(substring(ue.email from '@([^@]+)$')) = oad.domain
            WHERE ue.user_id = $1
              AND oad.organisation_id = $2
              AND ue.verified = TRUE
              AND oad.policy <> 'manual_only'
              AND oad.dns_verified_at IS NOT NULL
              AND NOT EXISTS (
                  SELECT 1 FROM organisation_members om
                  WHERE om.organisation_id = oad.organisation_id
                    AND om.user_id = $1
              )
            LIMIT 1
            "#,
        user_id,
        organisation_id,
    )
    .fetch_optional(db)
    .await?;

    Ok(row)
}

pub(super) async fn accept(
    db: &sqlx::PgPool,
    user_id: Uuid,
    organisation_id: Uuid,
) -> Result<AcceptedJoinOffer, AcceptJoinOfferError> {
    let mut tx = db
        .begin()
        .await
        .map_err(|e| AcceptJoinOfferError::Other(e.into()))?;
    let offer = find_join_offer(&mut *tx, user_id, organisation_id)
        .await
        .map_err(AcceptJoinOfferError::Other)?
        .ok_or(AcceptJoinOfferError::NotEligible)?;
    let inserted = members::add_member(&mut *tx, organisation_id, user_id, "member")
        .await
        .map_err(|e| AcceptJoinOfferError::Other(e.into()))?;
    let mut member = members::get_member_with_username(&mut *tx, organisation_id, user_id)
        .await
        .map_err(AcceptJoinOfferError::Other)?
        .ok_or_else(|| {
            AcceptJoinOfferError::Other(anyhow::anyhow!("member not found after insert"))
        })?;
    tx.commit()
        .await
        .map_err(|e| AcceptJoinOfferError::Other(e.into()))?;

    // The response uses the values returned by the insert, not the subsequent username lookup.
    member.user_id = inserted.user_id;
    member.role = inserted.role;
    member.created_at = inserted.created_at;
    Ok(AcceptedJoinOffer {
        member,
        matched_domain: offer.matched_domain,
    })
}
