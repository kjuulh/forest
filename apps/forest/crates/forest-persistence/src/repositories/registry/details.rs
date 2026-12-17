use anyhow::{Context, Result};
use sqlx::{PgPool, Row};

use super::DetailMetadata;

pub(super) async fn detail_metadata(
    db: &PgPool,
    organisation: &str,
    name: &str,
    version: &str,
) -> DetailMetadata {
    let visibility = sqlx::query_scalar::<_, String>(
        "SELECT CASE WHEN EXISTS (SELECT 1 FROM organisations o WHERE o.name = $1 AND o.visibility = 'public') THEN 'public'
                    ELSE COALESCE((SELECT p.visibility FROM projects p WHERE p.organisation = $1 AND p.project = $2 LIMIT 1), 'private') END",
    )
    .bind(organisation)
    .bind(name)
    .fetch_one(db)
    .await
    .unwrap_or_else(|_| "private".into());

    let shape = sqlx::query_scalar::<_, String>(
        "SELECT shape FROM components
             WHERE organisation = $1 AND name = $2 AND version = $3",
    )
    .bind(organisation)
    .bind(name)
    .bind(version)
    .fetch_one(db)
    .await
    .unwrap_or_else(|_| "component".into());

    let kind = sqlx::query_scalar::<_, String>(
        "SELECT kind FROM components
             WHERE organisation = $1 AND name = $2 AND version = $3",
    )
    .bind(organisation)
    .bind(name)
    .bind(version)
    .fetch_one(db)
    .await
    .unwrap_or_else(|_| "binary".into());

    DetailMetadata {
        visibility,
        shape,
        kind,
    }
}

pub(super) async fn readme_path(
    db: &PgPool,
    organisation: &str,
    name: &str,
    version: &str,
) -> Result<Option<String>> {
    let row = sqlx::query(
        "SELECT cf.file_path
         FROM component_files cf
         JOIN components c ON c.id = cf.component_id
         WHERE c.organisation = $1
           AND c.name = $2
           AND c.version = $3
           AND lower(cf.file_path) IN ('readme.md', 'readme', 'readme.markdown')
         ORDER BY lower(cf.file_path)
         LIMIT 1",
    )
    .bind(organisation)
    .bind(name)
    .bind(version)
    .fetch_optional(db)
    .await
    .context("query component_files for README")?;

    Ok(row.map(|row| row.get("file_path")))
}
