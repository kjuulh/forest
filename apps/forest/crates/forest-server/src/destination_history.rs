//! A destination's history (its event stream) must not keep credentials.
//!
//! When a metadata value moves into an organisation secret, the events that
//! recorded it before the move still hold the plaintext. `scrub` rewrites them
//! in place to hold the secret's reference instead:
//!
//! - every value equal to the moved one, under any key, and
//! - every raw (non-reference) value the moved key held earlier, since those
//!   are earlier versions of the same credential.
//!
//! The recorded update points every key holding the moved value at the
//! reference too (`replace_value`), so the scrubbed history, the latest event
//! and the projection agree.
//!
//! The rewrite runs in the transaction that records the move, so a reader sees
//! either the old history or the scrubbed one. Replaying the stream still ends
//! in the current state: each event replaces the metadata wholesale, and the
//! latest one already holds the reference. Events are otherwise immutable;
//! this is the one sanctioned rewrite, and it only ever removes a credential.

use std::collections::HashMap;

use anyhow::Context;
use sqlx::{Postgres, Transaction};

use crate::domains::destination;
use crate::services::destination_aggregate::{DestinationAggregateService, DestinationRecord};

/// What one move scrubs from one destination's history.
pub struct Scrub {
    pub organisation: String,
    pub name: String,
    pub key: String,
    pub value: String,
    pub reference: String,
}

/// The rewrite, in SQL so the plaintext never leaves the database. Bound as
/// $1 stream, $2 key, $3 moved value, $4 reference. A value is a reference when
/// it starts with `secret://`; see `forest_models::SecretReference`.
pub const SCRUB_SQL: &str = r#"
WITH rewritten AS (
    SELECT e.global_position,
           jsonb_set(e.data, '{metadata}', (
               SELECT jsonb_object_agg(
                   m.key,
                   CASE WHEN m.value #>> '{}' = $3
                          OR (m.key = $2 AND (m.value #>> '{}') NOT LIKE 'secret://%'
                              AND m.value #>> '{}' <> '')
                        THEN to_jsonb($4::text)
                        ELSE m.value END)
               FROM jsonb_each(e.data -> 'metadata') AS m
           )) AS data
      FROM es_events e
     WHERE e.stream_id = $1
       AND jsonb_typeof(e.data -> 'metadata') = 'object'
       AND e.data -> 'metadata' <> '{}'::jsonb
)
UPDATE es_events e
   SET data = r.data, payload_size = octet_length(r.data::text)
  FROM rewritten r
 WHERE e.global_position = r.global_position
   AND e.data IS DISTINCT FROM r.data
"#;

/// The metadata update that points every key holding `value` at `reference`.
pub fn replace_value(
    metadata: &HashMap<String, String>,
    value: &str,
    reference: &str,
) -> HashMap<String, String> {
    metadata
        .iter()
        .filter(|(_, v)| v.as_str() == value)
        .map(|(k, _)| (k.clone(), reference.to_string()))
        .collect()
}

/// The event stream id mire stores a destination's events under.
pub fn stream_id(organisation: &str, name: &str) -> String {
    format!(
        "{}-{}",
        <destination::DestinationAggregate as mire::Aggregate>::stream_category(),
        destination::stream_key(organisation, name)
    )
}

/// Points every key of `record` holding `record.metadata[key]` at `reference`
/// and scrubs that value from the destination's history, in one transaction.
pub async fn move_to_reference(
    destinations: &DestinationAggregateService,
    record: &DestinationRecord,
    key: &str,
    reference: &str,
) -> anyhow::Result<()> {
    let value = record.metadata.get(key).context("the key is not set")?;
    let scrub = Scrub {
        organisation: record.organisation.clone(),
        name: record.name.clone(),
        key: key.to_string(),
        value: value.clone(),
        reference: reference.to_string(),
    };
    let update = replace_value(&record.metadata, value, reference);
    destinations
        .save_metadata(
            &record.organisation,
            &record.name,
            update,
            true,
            Some(scrub),
        )
        .await
}

/// Rewrites the destination's earlier events; returns how many changed.
pub async fn scrub(tx: &mut Transaction<'_, Postgres>, scrub: &Scrub) -> anyhow::Result<u64> {
    let done = sqlx::query(SCRUB_SQL)
        .bind(stream_id(&scrub.organisation, &scrub.name))
        .bind(&scrub.key)
        .bind(&scrub.value)
        .bind(&scrub.reference)
        .execute(&mut **tx)
        .await?;
    Ok(done.rows_affected())
}

#[cfg(test)]
#[path = "destination_history_tests.rs"]
mod tests;
