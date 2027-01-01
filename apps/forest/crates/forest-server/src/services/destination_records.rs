//! Reads of the destination projection.

use anyhow::Context;
use sqlx::Row;
use uuid::Uuid;

use super::destination_aggregate::{DestinationAggregateService, DestinationRecord};

/// A projection query with the given filter, kept a literal for sqlx.
macro_rules! select {
    ($filter:literal) => {
        concat!(
            "SELECT id, organisation, name, metadata, sensitive_keys, environment,
                    environment_id, type_organisation, type_name, type_version
             FROM destinations ",
            $filter
        )
    };
}

impl DestinationAggregateService {
    pub async fn get(&self, destination_id: &Uuid) -> anyhow::Result<Option<DestinationRecord>> {
        let row = sqlx::query(select!("WHERE id = $1 LIMIT 1"))
            .bind(destination_id)
            .fetch_optional(&self.db)
            .await
            .context("get destination")?;

        let Some(row) = row else { return Ok(None) };

        Ok(Some(row_to_record(row)?))
    }

    pub async fn get_by_name(
        &self,
        organisation: &str,
        name: &str,
    ) -> anyhow::Result<Option<DestinationRecord>> {
        let row = sqlx::query(select!("WHERE organisation = $1 AND name = $2 LIMIT 1"))
            .bind(organisation)
            .bind(name)
            .fetch_optional(&self.db)
            .await
            .context("get destination by name")?;

        let Some(row) = row else { return Ok(None) };

        Ok(Some(row_to_record(row)?))
    }
}

fn row_to_record(row: sqlx::postgres::PgRow) -> anyhow::Result<DestinationRecord> {
    let metadata: serde_json::Value = row.get("metadata");
    let sensitive_keys: serde_json::Value = row.get("sensitive_keys");
    Ok(DestinationRecord {
        id: row.get("id"),
        organisation: row.get("organisation"),
        name: row.get("name"),
        environment: row.get("environment"),
        environment_id: row.get("environment_id"),
        metadata: serde_json::from_value(metadata).context("metadata is invalid")?,
        sensitive_keys: serde_json::from_value(sensitive_keys)
            .context("sensitive_keys is invalid")?,
        type_organisation: row.get("type_organisation"),
        type_name: row.get("type_name"),
        type_version: row.get("type_version"),
    })
}
