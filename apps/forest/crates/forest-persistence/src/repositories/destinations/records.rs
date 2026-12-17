use std::collections::HashMap;

use anyhow::Context;
use sqlx::{Row, postgres::PgRow};
use uuid::Uuid;

pub struct DestinationRecord {
    pub id: Uuid,
    pub organisation: String,
    pub name: String,
    pub environment: String,
    pub environment_id: Uuid,
    pub metadata: HashMap<String, String>,
    pub sensitive_keys: Vec<String>,
    pub type_organisation: String,
    pub type_name: String,
    pub type_version: i32,
}

impl DestinationRecord {
    pub(super) fn from_row(row: PgRow) -> anyhow::Result<Self> {
        let metadata: serde_json::Value = row.get("metadata");
        let sensitive_keys: serde_json::Value = row.get("sensitive_keys");
        Ok(Self {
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
}
