use std::collections::BTreeMap;

use anyhow::{Context, Result};
use serde_json::Value;
use sqlx::{PgPool, Row};

use super::{OrgToolRow, ToolFacetRow, versions::is_prerelease};

pub(super) async fn list_org_tools(db: &PgPool, organisation: &str) -> Result<Vec<OrgToolRow>> {
    let rows = sqlx::query(
        "SELECT c.organisation, c.name, c.version, c.shape,
                    cm.manifest_json::text AS manifest_json
             FROM components c
             LEFT JOIN component_manifests cm
               ON cm.component_id = c.id AND cm.version = c.version
             WHERE c.organisation = $1
               AND c.shape IN ('hybrid_component', 'tool_binary', 'tool_external')",
    )
    .bind(organisation)
    .fetch_all(db)
    .await
    .context("list org tools query")?;

    let mut by_name: BTreeMap<String, (String, String, Option<String>)> = BTreeMap::new();
    for r in rows {
        let name: String = r.get("name");
        let version: String = r.get("version");
        let shape: String = r.get("shape");
        let manifest_json: Option<String> = r.get("manifest_json");

        if is_prerelease(&version) {
            continue;
        }

        let candidate = (version, shape, manifest_json);
        match by_name.get(&name) {
            None => {
                by_name.insert(name, candidate);
            }
            Some((existing_version, _, _)) => {
                if version_gt(&candidate.0, existing_version) {
                    by_name.insert(name, candidate);
                }
            }
        }
    }

    let mut out = Vec::with_capacity(by_name.len());
    for (name, (version, shape, manifest_json)) in by_name {
        let manifest_value: Option<Value> = manifest_json
            .as_deref()
            .and_then(|j| serde_json::from_str(j).ok());

        let tool = manifest_value.as_ref().and_then(tool_facet);

        let upstream_host = if shape == "tool_external" {
            manifest_value
                .as_ref()
                .and_then(external_tool_upstream_host)
        } else {
            None
        };

        out.push(OrgToolRow {
            organisation: organisation.to_string(),
            name,
            latest_version: version,
            shape,
            tool,
            upstream_host,
        });
    }
    Ok(out)
}

fn version_gt(a: &str, b: &str) -> bool {
    fn parts(v: &str) -> [u64; 3] {
        let core = v.split(['-', '+']).next().unwrap_or(v);
        let mut p = [0u64; 3];
        for (i, segment) in core.split('.').enumerate().take(3) {
            p[i] = segment.parse().unwrap_or(0);
        }
        p
    }
    parts(a) > parts(b)
}

pub fn tool_facet(manifest: &Value) -> Option<ToolFacetRow> {
    let t = manifest.get("tool")?;
    Some(ToolFacetRow {
        name: t
            .get("name")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string(),
        argv_passthrough: t
            .get("argv_passthrough")
            .and_then(|v| v.as_bool())
            .unwrap_or(true),
        description: t
            .get("description")
            .and_then(|v| v.as_str())
            .map(str::to_string),
    })
}

pub fn external_tool_upstream_host(manifest: &Value) -> Option<String> {
    let url = manifest
        .get("platforms")?
        .as_object()?
        .values()
        .next()?
        .get("url")?
        .as_str()?;
    let rest = url
        .strip_prefix("https://")
        .or_else(|| url.strip_prefix("http://"))?;
    let host = rest.split('/').next()?;
    if host.is_empty() {
        None
    } else {
        Some(host.to_string())
    }
}
