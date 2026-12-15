//! Project membership for organisation presets. Live materialization and a
//! pinned manifest preview evaluate the same selector against their respective
//! project metadata without modifying the selector or the project.

use std::collections::{BTreeMap, BTreeSet};

use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_json::Value;

#[cfg(test)]
mod tests;

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProjectSelector {
    #[serde(default)]
    pub include_projects: Vec<String>,
    #[serde(default)]
    pub exclude_projects: Vec<String>,
    #[serde(default)]
    pub name_regex: Option<String>,
    #[serde(default)]
    pub metadata_match: BTreeMap<String, String>,
    #[serde(default)]
    pub tags: Vec<String>,
}

impl ProjectSelector {
    pub fn matches(&self, project: &str, metadata: &Value) -> Result<bool, regex::Error> {
        if !self.include_projects.is_empty()
            && !self.include_projects.iter().any(|name| name == project)
        {
            return Ok(false);
        }
        if self.exclude_projects.iter().any(|name| name == project) {
            return Ok(false);
        }
        if let Some(pattern) = &self.name_regex {
            if !Regex::new(pattern)?.is_match(project) {
                return Ok(false);
            }
        }
        if !self.metadata_match.iter().all(|(key, expected)| {
            metadata_value_at(metadata, key).and_then(Value::as_str) == Some(expected.as_str())
        }) {
            return Ok(false);
        }
        if self.tags.is_empty() {
            return Ok(true);
        }
        let actual = metadata_tags(metadata);
        Ok(self.tags.iter().all(|tag| actual.contains(tag.as_str())))
    }
}

fn metadata_value_at<'a>(metadata: &'a Value, key: &str) -> Option<&'a Value> {
    key.split('.')
        .try_fold(metadata, |current, part| current.get(part))
}

fn metadata_tags(metadata: &Value) -> BTreeSet<&str> {
    match metadata.get("tags") {
        Some(Value::Array(values)) => values.iter().filter_map(Value::as_str).collect(),
        Some(Value::String(tags)) => tags
            .split(',')
            .map(str::trim)
            .filter(|tag| !tag.is_empty())
            .collect(),
        _ => BTreeSet::new(),
    }
}
