use std::collections::BTreeSet;

use anyhow::{Context, bail};
use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use uuid::Uuid;

use crate::{
    org_presets::DesiredPreset,
    policies::aggregate::validate_policy_config,
    preset_selection::ProjectSelector,
    release_pipelines::{PipelineStages, validate_pipeline},
    triggers::{TriggerPatterns, TriggerTargets},
};

pub use crate::policies::aggregate::RESOURCE_TYPE as RESOURCE_POLICY;
pub use crate::triggers::RESOURCE_TYPE as RESOURCE_TRIGGER;
pub const RESOURCE_RELEASE_PIPELINE: &str = "release_pipeline";

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StoredOrgPolicyRule {
    pub name: String,
    pub enabled: bool,
    pub policy_type: String,
    pub config: Value,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct StoredOrgTriggerRule {
    pub name: String,
    pub enabled: bool,
    #[serde(default)]
    pub branch_pattern: Option<String>,
    #[serde(default)]
    pub title_pattern: Option<String>,
    #[serde(default)]
    pub author_pattern: Option<String>,
    #[serde(default)]
    pub commit_message_pattern: Option<String>,
    #[serde(default)]
    pub source_type_pattern: Option<String>,
    #[serde(default)]
    pub target_environments: Vec<String>,
    #[serde(default)]
    pub target_destinations: Vec<String>,
    pub force_release: bool,
    pub use_pipeline: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StoredOrgReleasePipelineRule {
    pub name: String,
    pub enabled: bool,
    pub stages: PipelineStages,
}

#[derive(Debug, Clone)]
pub struct OrgRuleSetInput {
    pub organisation: String,
    pub name: String,
    pub enabled: bool,
    pub selector: ProjectSelector,
    pub policies: Vec<StoredOrgPolicyRule>,
    pub triggers: Vec<StoredOrgTriggerRule>,
    pub release_pipelines: Vec<StoredOrgReleasePipelineRule>,
}

#[derive(Debug, Clone)]
pub struct OrgRuleSetRecord {
    pub id: Uuid,
    pub organisation: String,
    pub name: String,
    pub enabled: bool,
    pub selector: ProjectSelector,
    pub policies: Vec<StoredOrgPolicyRule>,
    pub triggers: Vec<StoredOrgTriggerRule>,
    pub release_pipelines: Vec<StoredOrgReleasePipelineRule>,
    pub created_at: chrono::DateTime<chrono::Utc>,
    pub updated_at: chrono::DateTime<chrono::Utc>,
}

impl OrgRuleSetRecord {
    pub fn plan_project(
        &self,
        id: Uuid,
        name: &str,
        metadata: &Value,
    ) -> anyhow::Result<DesiredPreset> {
        if !self.enabled {
            return Ok(DesiredPreset::default());
        }
        let resources = self
            .policies
            .iter()
            .map(|r| (RESOURCE_POLICY, r.name.as_str()))
            .chain(
                self.triggers
                    .iter()
                    .map(|r| (RESOURCE_TRIGGER, r.name.as_str())),
            )
            .chain(
                self.release_pipelines
                    .iter()
                    .map(|r| (RESOURCE_RELEASE_PIPELINE, r.name.as_str())),
            );
        let desired = DesiredPreset::plan(
            &self.selector,
            std::iter::once((id, name, metadata)),
            resources,
        )
        .context("invalid selector name_regex")?;
        if !desired.matching_projects.is_empty() {
            validate_rules(&self.policies, &self.triggers, &self.release_pipelines)?;
        }
        Ok(desired)
    }
}

impl StoredOrgTriggerRule {
    pub fn patterns(&self) -> TriggerPatterns {
        TriggerPatterns {
            branch: self.branch_pattern.clone(),
            title: self.title_pattern.clone(),
            author: self.author_pattern.clone(),
            commit_message: self.commit_message_pattern.clone(),
            source_type: self.source_type_pattern.clone(),
        }
    }

    pub fn targets(&self) -> TriggerTargets {
        TriggerTargets {
            environments: self.target_environments.clone(),
            destinations: self.target_destinations.clone(),
        }
    }
}

pub fn validate_rule_set_input(input: &OrgRuleSetInput) -> anyhow::Result<()> {
    require_name("organisation", &input.organisation)?;
    require_name("rule set name", &input.name)?;
    validate_selector(&input.selector)?;
    validate_rules(&input.policies, &input.triggers, &input.release_pipelines)
}

fn validate_rules(
    policies: &[StoredOrgPolicyRule],
    triggers: &[StoredOrgTriggerRule],
    release_pipelines: &[StoredOrgReleasePipelineRule],
) -> anyhow::Result<()> {
    validate_unique_names("policy", policies.iter().map(|r| r.name.as_str()))?;
    for rule in policies {
        require_name("policy name", &rule.name)?;
        validate_policy_config(&rule.policy_type, &rule.config)
            .with_context(|| format!("invalid policy rule '{}'", rule.name))?;
    }

    validate_unique_names("trigger", triggers.iter().map(|r| r.name.as_str()))?;
    for rule in triggers {
        require_name("trigger name", &rule.name)?;
        validate_trigger_rule(rule)
            .with_context(|| format!("invalid trigger rule '{}'", rule.name))?;
    }

    validate_unique_names(
        "release pipeline",
        release_pipelines.iter().map(|r| r.name.as_str()),
    )?;
    for rule in release_pipelines {
        require_name("release pipeline name", &rule.name)?;
        validate_pipeline(&rule.stages)
            .with_context(|| format!("invalid release pipeline rule '{}'", rule.name))?;
    }

    Ok(())
}

fn validate_selector(selector: &ProjectSelector) -> anyhow::Result<()> {
    if let Some(pattern) = &selector.name_regex {
        Regex::new(pattern).context("invalid selector name_regex")?;
    }

    for name in selector
        .include_projects
        .iter()
        .chain(selector.exclude_projects.iter())
    {
        require_name("selector project name", name)?;
    }

    for key in selector.metadata_match.keys() {
        require_name("selector metadata key", key)?;
    }

    for tag in &selector.tags {
        require_name("selector tag", tag)?;
    }

    Ok(())
}

fn validate_trigger_rule(rule: &StoredOrgTriggerRule) -> anyhow::Result<()> {
    validate_optional_regex(&rule.branch_pattern, "branch_pattern")?;
    validate_optional_regex(&rule.title_pattern, "title_pattern")?;
    validate_optional_regex(&rule.author_pattern, "author_pattern")?;
    validate_optional_regex(&rule.commit_message_pattern, "commit_message_pattern")?;
    validate_optional_regex(&rule.source_type_pattern, "source_type_pattern")?;

    if !rule.use_pipeline
        && rule.target_environments.is_empty()
        && rule.target_destinations.is_empty()
    {
        bail!(
            "at least one target_environment or target_destination is required (or use_pipeline=true)"
        );
    }

    Ok(())
}

fn validate_optional_regex(pattern: &Option<String>, field: &str) -> anyhow::Result<()> {
    if let Some(pattern) = pattern {
        Regex::new(pattern).with_context(|| format!("invalid regex for {field}"))?;
    }
    Ok(())
}

fn validate_unique_names<'a>(
    resource_type: &str,
    names: impl Iterator<Item = &'a str>,
) -> anyhow::Result<()> {
    let mut seen = BTreeSet::new();
    for name in names {
        if !seen.insert(name) {
            bail!("duplicate {resource_type} rule name '{name}'");
        }
    }
    Ok(())
}

fn require_name(field: &str, value: &str) -> anyhow::Result<()> {
    if value.trim().is_empty() {
        bail!("{field} is required");
    }
    Ok(())
}
