use anyhow::{Context, Result};
use sqlx::{PgPool, Row};
use uuid::Uuid;

use super::{BinaryId, FileComponent};

pub(super) async fn get_component_files_identity(
    db: &PgPool,
    component_id: Uuid,
) -> Result<Option<(String, String)>> {
    Ok(
        sqlx::query_as("SELECT organisation, name FROM components WHERE id = $1")
            .bind(component_id)
            .fetch_optional(db)
            .await?,
    )
}

pub(super) async fn file_component(
    db: &PgPool,
    component_id: Uuid,
) -> Result<Option<FileComponent>> {
    let row = sqlx::query("SELECT name, organisation, version FROM components WHERE id = $1")
        .bind(component_id)
        .fetch_optional(db)
        .await
        .context("get component for file streaming")?;

    Ok(row.map(|row| FileComponent {
        organisation: row.get("organisation"),
        name: row.get("name"),
        version: row.get("version"),
    }))
}

pub(super) async fn file_paths(db: &PgPool, component_id: Uuid) -> Result<Vec<String>> {
    let rows = sqlx::query(
        "SELECT file_path FROM component_files
             WHERE component_id = $1
             ORDER BY file_path ASC",
    )
    .bind(component_id)
    .fetch_all(db)
    .await
    .context("list component files")?;

    Ok(rows.into_iter().map(|row| row.get("file_path")).collect())
}

pub(super) async fn binary(
    db: &PgPool,
    id: &BinaryId<'_>,
) -> Result<Option<(Option<String>, String, i64)>> {
    let BinaryId {
        organisation,
        name,
        version,
        os,
        arch,
    } = *id;
    sqlx::query_as(
        "SELECT ca.storage_path, ca.sha256, ca.size_bytes
             FROM component_artifacts ca
             JOIN components c ON c.id = ca.component_id
             WHERE c.organisation = $1 AND c.name = $2 AND ca.version = $3
               AND ca.os = $4 AND ca.arch = $5",
    )
    .bind(organisation)
    .bind(name)
    .bind(version)
    .bind(os)
    .bind(arch)
    .fetch_optional(db)
    .await
    .context("look up binary artifact")
}
