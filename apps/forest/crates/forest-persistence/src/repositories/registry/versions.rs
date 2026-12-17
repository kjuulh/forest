use anyhow::{Context, Result};
use chrono::{DateTime, Utc};
use sqlx::{PgPool, Row, postgres::PgRow};
use uuid::Uuid;

use super::{ComponentVersion, ComponentVersionInfo};

pub(super) async fn get_component(
    db: &PgPool,
    name: &str,
    organisation: &str,
) -> Result<Option<ComponentVersion>> {
    let rows = sqlx::query(
        "SELECT id, name, organisation, version
             FROM components
             WHERE name = $1 AND organisation = $2",
    )
    .bind(name)
    .bind(organisation)
    .fetch_all(db)
    .await
    .context("get component")?;

    let versions = rows.iter().map(|r| r.get::<&str, _>("version"));
    let chosen = pick_latest_version(versions);
    let latest = chosen.and_then(|want| rows.iter().find(|r| r.get::<&str, _>("version") == want));
    Ok(latest.map(component_version))
}

pub(super) async fn get_component_version(
    db: &PgPool,
    name: &str,
    organisation: &str,
    version: &str,
) -> Result<Option<ComponentVersion>> {
    let row = sqlx::query(
        "SELECT id, name, organisation, version
             FROM components
             WHERE name = $1 AND organisation = $2 AND version = $3",
    )
    .bind(name)
    .bind(organisation)
    .bind(version)
    .fetch_optional(db)
    .await
    .context("get component version")?;

    Ok(row.as_ref().map(component_version))
}

fn component_version(row: &PgRow) -> ComponentVersion {
    ComponentVersion {
        id: row.get::<Uuid, _>("id").to_string(),
        name: row.get("name"),
        organisation: row.get("organisation"),
        version: row.get("version"),
    }
}

pub(super) async fn get_manifest(
    db: &PgPool,
    organisation: &str,
    name: &str,
    version: &str,
) -> Result<Option<String>> {
    let row = sqlx::query(
        "SELECT cm.manifest_json::text as manifest_json
             FROM component_manifests cm
             JOIN components c ON c.id = cm.component_id
             WHERE c.organisation = $1 AND c.name = $2 AND cm.version = $3",
    )
    .bind(organisation)
    .bind(name)
    .bind(version)
    .fetch_optional(db)
    .await
    .context("get manifest")?;

    Ok(row.map(|r| r.get("manifest_json")))
}

pub(super) async fn list_versions(
    db: &PgPool,
    organisation: &str,
    name: &str,
) -> Result<Vec<ComponentVersionInfo>> {
    let mut rows = sqlx::query(
        "SELECT c.version, c.kind, c.created,
                    COALESCE(
                        (SELECT json_agg(ca.os || '_' || ca.arch)
                         FROM component_artifacts ca
                         WHERE ca.component_id = c.id AND ca.version = c.version),
                        '[]'::json
                    )::text as platforms,
                    COALESCE(
                        (SELECT cm.manifest_json->>'protocol_version'
                         FROM component_manifests cm
                         WHERE cm.component_id = c.id AND cm.version = c.version),
                        ''
                    ) as protocol_version
             FROM components c
             WHERE c.organisation = $1 AND c.name = $2",
    )
    .bind(organisation)
    .bind(name)
    .fetch_all(db)
    .await
    .context("list versions")?;

    rows.sort_by(|a, b| compare_versions(b.get("version"), a.get("version")));

    let mut versions = Vec::with_capacity(rows.len());
    for row in rows {
        let platforms_json: &str = row.get("platforms");
        let platforms = serde_json::from_str(platforms_json).unwrap_or_default();

        versions.push(ComponentVersionInfo {
            version: row.get("version"),
            protocol_version: row.get("protocol_version"),
            kind: row.get("kind"),
            platforms,
            created_at: row.get::<DateTime<Utc>, _>("created").to_rfc3339(),
        });
    }

    Ok(versions)
}

fn compare_versions(a: &str, b: &str) -> std::cmp::Ordering {
    match (semver::Version::parse(a), semver::Version::parse(b)) {
        (Ok(a), Ok(b)) => a.cmp(&b),
        (Ok(_), Err(_)) => std::cmp::Ordering::Greater,
        (Err(_), Ok(_)) => std::cmp::Ordering::Less,
        (Err(_), Err(_)) => a.cmp(b),
    }
}

fn pick_latest_version<'a>(versions: impl Iterator<Item = &'a str> + Clone) -> Option<&'a str> {
    versions
        .clone()
        .filter(|v| !is_prerelease(v))
        .max_by(|a, b| compare_versions(a, b))
        .or_else(|| versions.max_by(|a, b| compare_versions(a, b)))
}

pub(super) fn is_prerelease(v: &str) -> bool {
    let core = v.split('+').next().unwrap_or(v);
    core.contains('-')
}

#[cfg(test)]
mod tests;
