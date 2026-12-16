//! A GitHub revision can drive only its owner-pinned destination. The source
//! comes from destination configuration, never the submitted repository files.
use std::collections::{BTreeMap, HashMap, HashSet};

use anyhow::{Context, ensure};
use serde::Deserialize;
use serde_json::Value;
use sha2::{Digest, Sha256};

use crate::{
    direct_route::{ReleaseRefused, TERRAFORM},
    pr_preview::{PullRequestPreview, validate_plan_only_pipeline},
    release_pipelines::{PipelineStages, StageConfig},
};

pub const CONFIG: &str = "forest_github_source";
pub const TARGET: &str = "forest_native_destination";
pub const PUSH: &str = "github_native_push";
pub const PREVIEW: &str = "github_pr_preview";
pub const DESTINATION_ID: &str = "forest_github_destination";

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Source {
    project: String,
    repository: String,
    repository_id: std::num::NonZeroU64,
    installation_id: std::num::NonZeroU64,
    branch: String,
    #[serde(default, rename = "includes")]
    _includes: Vec<String>,
    #[serde(default, rename = "exclude")]
    _exclude: Option<String>,
}

pub struct Revision<'a> {
    pub project: &'a str,
    pub environment: &'a str,
    pub destination: &'a str,
    pub destination_id: uuid::Uuid,
    pub source: &'a str,
    pub metadata: &'a HashMap<String, String>,
    pub reference: &'a Value,
    pub items: &'a Value,
}

pub struct Deployment {
    pub environment: String,
    pub destination: String,
    pub branch: String,
    pub proposed: bool,
    files: BTreeMap<String, String>,
    source_codec: bool,
}

fn literal(value: &str) -> bool {
    !value.is_empty()
        && value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
}

impl Revision<'_> {
    pub fn bind(self, raw: &str) -> anyhow::Result<Deployment> {
        let config: Source = serde_json::from_str(raw).context("invalid GitHub source")?;
        let label = |key: &str| self.metadata.get(key).map(String::as_str);
        let sha = self.reference["commit_sha"]
            .as_str()
            .context("missing revision")?;
        ensure!(
            sha.len() == 40
                && sha
                    .bytes()
                    .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase()),
            "invalid GitHub revision"
        );
        ensure!(
            config.project == self.project
                && !config.branch.is_empty()
                && self.reference["commit_branch"] == config.branch
                && self.reference["repo_url"]
                    == format!("https://github.com/{}", config.repository)
                && label(TARGET) == Some(self.destination)
                && label(DESTINATION_ID) == Some(self.destination_id.to_string().as_str())
                && label("forest_native_repository_id")
                    == Some(config.repository_id.to_string().as_str())
                && label("forest_native_installation_id")
                    == Some(config.installation_id.to_string().as_str())
                && label("forest_github_source_sha256")
                    == Some(format!("{:x}", Sha256::digest(raw)).as_str()),
            "GitHub revision does not match the destination source"
        );
        let preview =
            PullRequestPreview::from_metadata(self.metadata).map_err(anyhow::Error::msg)?;
        if let Some(pr) = &preview {
            ensure!(
                self.source == PREVIEW
                    && pr.candidate == sha
                    && pr.target_branch == config.branch
                    && pr.repository_id == config.repository_id.to_string()
                    && pr.installation_id == config.installation_id.to_string(),
                "wrong pull request revision"
            );
        } else {
            ensure!(self.source == PUSH, "expected a protected branch push");
        }
        ensure!(
            literal(self.destination) && literal(self.environment),
            "expected literal deployment coordinates"
        );
        let Some([item]) = self.items.as_array().map(Vec::as_slice) else {
            anyhow::bail!("expected one deployment");
        };
        ensure!(
            item["env"] == self.environment
                && item["destination"] == format!("^{}$", self.destination)
                && item["destination_type"] == TERRAFORM
                && item["config"].is_null(),
            "expected one exact deployment without overrides"
        );
        let files: BTreeMap<String, String> = serde_json::from_str(
            label("forest_native_files").context("missing source inventory")?,
        )?;
        ensure!(
            files.contains_key(".terraform.lock.hcl")
                && files.contains_key("forest/config.json")
                && files.keys().all(|path| !path.contains('\\')
                    && !path.split('/').any(|p| matches!(p, "" | "." | ".."))),
            "invalid GitHub file inventory"
        );
        Ok(Deployment {
            environment: self.environment.into(),
            destination: self.destination.into(),
            branch: config.branch,
            proposed: preview.is_some(),
            files,
            source_codec: label(forest_manifest::native_asset::SOURCE_CODEC_KEY)
                == Some(forest_manifest::native_asset::SOURCE_CODEC_V1),
        })
    }
}

/// Whether a delivery repeats an already annotated revision. Dotted `forest.` keys, the title,
/// message and version describe the revision and may differ between deliveries; plan results
/// are added after annotation.
pub fn same_revision(previous: (&Value, &Value), delivered: (&Value, &Value)) -> bool {
    let authority = |metadata: &Value| -> Option<BTreeMap<String, Value>> {
        Some(
            metadata
                .as_object()?
                .iter()
                .filter(|(key, _)| {
                    !key.starts_with("forest.") && !key.starts_with("forest_pr_plan_")
                })
                .map(|(key, value)| (key.clone(), value.clone()))
                .collect(),
        )
    };
    let revision = |reference: &Value| {
        ["commit_sha", "commit_branch", "repo_url"].map(|key| reference[key].clone())
    };
    authority(previous.0).is_some()
        && authority(previous.0) == authority(delivered.0)
        && revision(previous.1) == revision(delivered.1)
}

impl Deployment {
    pub fn branch_pattern(&self) -> String {
        format!("^{}$", regex::escape(&self.branch).replace(r"\-", "-"))
    }

    pub fn permits<'a>(&self, policies: impl IntoIterator<Item = &'a Value>) -> bool {
        let exact = self.branch_pattern();
        let mut pinned = false;
        for policy in policies {
            let Some(env) = policy["target_environment"].as_str() else {
                return false;
            };
            if env != self.environment {
                continue;
            }
            let Some(pattern) = policy["branch_pattern"].as_str() else {
                return false;
            };
            if pattern == exact {
                pinned = true;
            } else if !regex::Regex::new(pattern).is_ok_and(|re| re.is_match(&self.branch)) {
                return false;
            }
        }
        pinned
    }

    pub fn validate_pipeline(&self, stages: &PipelineStages) -> anyhow::Result<()> {
        let plan_id = format!("plan-{}", self.destination);
        let plan = stages.get(&plan_id).context("missing GitHub plan stage")?;
        ensure!(
            plan.depends_on.is_empty()
                && matches!(&plan.config, StageConfig::Plan {
            environment, auto_approve, destroy: false, approval_policies, ..
        } if *environment == self.environment && *auto_approve == self.proposed && approval_policies.is_empty()),
            "wrong GitHub plan stage"
        );
        if self.proposed {
            validate_plan_only_pipeline(stages).map_err(anyhow::Error::msg)?;
            ensure!(stages.len() == 1, "proposed releases can only plan");
        } else {
            let deploy = stages
                .get(&format!("deploy-{}", self.destination))
                .context("missing GitHub deploy stage")?;
            ensure!(
                stages.len() == 2
                    && deploy.depends_on == [plan_id]
                    && matches!(&deploy.config, StageConfig::Deploy { environment } if *environment == self.environment),
                "deploy must depend on its manual plan"
            );
        }
        Ok(())
    }

    /// Check the exact bytes that will be handed to the executor, including
    /// decoded binary assets. A valid inventory alone is not proof of content.
    pub fn verify_files<'a>(
        &self,
        files: impl Iterator<Item = (&'a str, &'a str, &'a str, &'a str)>,
    ) -> anyhow::Result<()> {
        let selector = format!("^{}$", self.destination);
        let root = format!("{}/{selector}/{TERRAFORM}/", self.environment);
        let mut seen = HashSet::new();
        for (path, env, target, content) in files {
            let name = path
                .strip_prefix(&root)
                .context("wrong GitHub deployment root")?;
            ensure!(
                env == self.environment && target == selector && seen.insert(name),
                "unexpected GitHub deployment file"
            );
            let pin = self
                .files
                .get(name)
                .ok_or(ReleaseRefused("unapproved deployment file"))?;
            let bytes = if self.source_codec {
                forest_manifest::native_asset::source_bytes(name, content)
            } else {
                forest_manifest::native_asset::bytes(name, content)
            }
            .map_err(ReleaseRefused)?;
            if pin != &format!("{:x}", Sha256::digest(&bytes)) {
                return Err(ReleaseRefused("deployment files differ from approved build").into());
            }
        }
        ensure!(
            seen.len() == self.files.len(),
            "incomplete GitHub deployment"
        );
        Ok(())
    }
}

#[cfg(test)]
mod tests;
