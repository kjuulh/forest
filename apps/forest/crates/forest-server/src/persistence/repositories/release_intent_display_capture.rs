use anyhow::Context;
use mire::{Event, ExpectedVersion, TransactionScope};
use uuid::Uuid;

use crate::domains::release_intent_display::{CATEGORY, DisplayNotice, IntentKey, stream_id};

/// Call once per transaction, after all source writes and locks. Append in
/// intent order so overlapping batches take Mire stream locks in the same order.
pub(crate) async fn capture(
    scope: &mut TransactionScope<'_>,
    intent_ids: &[Uuid],
) -> anyhow::Result<()> {
    if intent_ids.is_empty() {
        return Ok(());
    }
    let keys: Vec<IntentKey> = sqlx::query_as(
        "SELECT o.id AS org_id, p.id AS project_id, i.id AS intent_id FROM release_intents i
         JOIN projects p ON p.id = i.project_id
         JOIN organisations o ON o.name = p.organisation
         WHERE i.id = ANY($1) ORDER BY i.id",
    )
    .bind(intent_ids)
    .fetch_all(&mut **scope.tx())
    .await
    .context("look up display notice keys")?;

    for key in keys {
        scope
            .append(
                &stream_id(key.intent_id),
                CATEGORY,
                ExpectedVersion::Any,
                &[Event::new(DisplayNotice::IntentDisplayChanged(key))],
            )
            .await
            .context("append release intent display notice")?;
    }
    Ok(())
}
