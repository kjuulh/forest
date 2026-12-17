use std::{
    fmt::Display,
    path::PathBuf,
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use anyhow::Context;

use crate::direct_route::DeploymentItem;

const ITEM_RECORD_SUFFIX: &str = "forest/config.json";

pub fn uses_native_asset_codec(codec: Option<&str>) -> bool {
    codec == Some(forest_manifest::native_asset::SOURCE_CODEC_V1)
}

pub struct StagingArtifactID {
    id: uuid::Uuid,
    created: SystemTime,
}

impl StagingArtifactID {
    pub fn new(id: uuid::Uuid, created: SystemTime) -> Self {
        Self { id, created }
    }

    pub fn id(&self) -> &uuid::Uuid {
        &self.id
    }
}

impl TryFrom<&str> for StagingArtifactID {
    type Error = anyhow::Error;

    fn try_from(value: &str) -> Result<Self, Self::Error> {
        let Some((start, end)) = value.split_once(".") else {
            anyhow::bail!("id contains no '.' seperator")
        };

        Ok(Self {
            id: end
                .parse::<uuid::Uuid>()
                .context("failed to parsed id as uuid (v4)")?,
            created: SystemTime::UNIX_EPOCH
                .checked_add(Duration::from_secs(
                    start
                        .parse::<u64>()
                        .context("failed to parse timestamp as unsigned int 64")?,
                ))
                .context("time is not valid")?,
        })
    }
}

impl Display for StagingArtifactID {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_fmt(format_args!(
            "{}.{}",
            self.created
                .duration_since(UNIX_EPOCH)
                .expect("to be able to get timestamp")
                .as_secs(),
            self.id
        ))
    }
}

pub struct ParsedItem {
    pub root: PathBuf,
    pub item: DeploymentItem,
}

pub fn parse_items(files: &[(PathBuf, String)]) -> anyhow::Result<Vec<ParsedItem>> {
    let mut parsed = Vec::new();

    for (path, content) in files {
        if !path.ends_with(ITEM_RECORD_SUFFIX) {
            continue;
        }

        let item: DeploymentItem = serde_json::from_str(content)
            .with_context(|| format!("parse the deployment item recorded at {}", path.display()))?;

        if item.env.is_empty() || item.destination.is_empty() {
            anyhow::bail!(
                "the deployment item recorded at {} names no {}",
                path.display(),
                if item.env.is_empty() {
                    "environment"
                } else {
                    "destination"
                },
            );
        }

        let root = path
            .parent()
            .and_then(|p| p.parent())
            .map(|p| p.to_path_buf())
            .unwrap_or_default();

        parsed.push(ParsedItem { root, item });
    }

    parsed.sort_by_key(|p| std::cmp::Reverse(p.root.components().count()));
    Ok(parsed)
}

pub fn attribute_files<'a>(
    files: &'a [(PathBuf, String)],
    items: &[ParsedItem],
) -> Vec<(&'a str, String, String)> {
    let mut attributed = Vec::new();

    for (path, _) in files {
        let Some(found) = items.iter().find(|p| path.starts_with(&p.root)) else {
            continue;
        };
        let Some(name) = path.to_str() else {
            continue;
        };

        attributed.push((name, found.item.env.clone(), found.item.destination.clone()));
    }

    attributed
}
