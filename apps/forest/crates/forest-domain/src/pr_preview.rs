//! Pull request identity shared by configured GitHub sources and the HubSpot pilot.
//!
//! A preview annotation is an ordinary Forest annotation carrying server-side
//! route metadata. The destination plan path reads its exact source and state
//! only after this module accepts the metadata.

use std::collections::{BTreeMap, HashMap};

use crate::release_pipelines::{PipelineStages, StageConfig};

pub const ORGANISATION: &str = "understory";
pub const PROJECT: &str = "infrastructure-hubspot";
pub const ENVIRONMENT: &str = "hubspot";
pub const DESTINATION: &str = "hubspot";
pub const MARKER_KEY: &str = "forest_pr_preview";
pub const MARKER_VALUE: &str = "hubspot";
pub const HEAD_KEY: &str = "forest_pr_head";
pub const BASE_KEY: &str = "forest_pr_base";
pub const CANDIDATE_KEY: &str = "forest_pr_candidate";
pub const INSTALLATION_KEY: &str = "forest_pr_installation_id";
pub const REPOSITORY_KEY: &str = "forest_pr_repository_id";
pub const NUMBER_KEY: &str = "forest_pr_number";
pub const TARGET_BRANCH_KEY: &str = "forest_pr_target_branch";
pub const PLAN_STATE_KEY: &str = "forest_pr_plan_state";
pub const PLAN_SUMMARY_KEY: &str = "forest_pr_plan_summary";
pub const PLAN_DIFF_KEY: &str = "forest_pr_plan_diff";
pub const PLAN_FAILURE_KEY: &str = "forest_pr_plan_failure";

pub const PLAN_STATE_READY: &str = "ready";
pub const PLAN_STATE_FAILED: &str = "failed";

/// Only a worker or the server's terminal failure path can supply preview results.
pub fn strip_plan_results(metadata: &mut HashMap<String, String>) {
    for key in [
        PLAN_STATE_KEY,
        PLAN_SUMMARY_KEY,
        PLAN_DIFF_KEY,
        PLAN_FAILURE_KEY,
    ] {
        metadata.remove(key);
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PullRequestPreview {
    configured: bool,
    pub head: String,
    pub base: String,
    pub candidate: String,
    pub installation_id: String,
    pub repository_id: String,
    pub number: String,
    pub target_branch: String,
}

impl PullRequestPreview {
    /// Returns `Ok(None)` for an ordinary annotation. A present marker is
    /// always validated, so a typo cannot silently take the normal release path.
    pub fn from_metadata(metadata: &HashMap<String, String>) -> Result<Option<Self>, String> {
        let Some(marker) = metadata.get(MARKER_KEY) else {
            return Ok(None);
        };
        let configured = match marker.as_str() {
            MARKER_VALUE => false,
            "native" => true,
            _ => return Err("unknown pull request preview marker".into()),
        };
        let sha = |key: &str| -> Result<String, String> {
            let value = metadata
                .get(key)
                .ok_or_else(|| format!("preview annotation is missing {key}"))?;
            if value.len() != 40
                || !value
                    .bytes()
                    .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
            {
                return Err(format!("preview annotation has an invalid {key}"));
            }
            Ok(value.clone())
        };
        let positive = |key: &str| -> Result<String, String> {
            let value = metadata
                .get(key)
                .ok_or_else(|| format!("preview annotation is missing {key}"))?;
            if value.is_empty()
                || !value.bytes().all(|b| b.is_ascii_digit())
                || value.parse::<u64>().ok().is_none_or(|v| v == 0)
            {
                return Err(format!("preview annotation has an invalid {key}"));
            }
            Ok(value.clone())
        };
        let target_branch = metadata
            .get(TARGET_BRANCH_KEY)
            .filter(|branch| !branch.is_empty() && (configured || branch.as_str() == "main"))
            .ok_or_else(|| "invalid preview target branch".to_owned())?;
        Ok(Some(Self {
            configured,
            head: sha(HEAD_KEY)?,
            base: sha(BASE_KEY)?,
            candidate: sha(CANDIDATE_KEY)?,
            installation_id: positive(INSTALLATION_KEY)?,
            repository_id: positive(REPOSITORY_KEY)?,
            number: positive(NUMBER_KEY)?,
            target_branch: target_branch.clone(),
        }))
    }

    pub fn configured(&self) -> bool {
        self.configured
    }

    /// The only approved destination for the pilot.
    pub fn validate_route(
        &self,
        organisation: &str,
        project: &str,
        destination: &str,
        environment: &str,
    ) -> Result<(), String> {
        if !self.configured
            && organisation == ORGANISATION
            && project == PROJECT
            && destination == DESTINATION
            && environment == ENVIRONMENT
        {
            Ok(())
        } else {
            Err("pull request preview is not approved for this destination".into())
        }
    }

    /// Safe wake-up metadata for the Forage durable subscription.
    pub fn event_metadata(
        &self,
        project: &str,
        environment: &str,
        destination: &str,
        state: &str,
    ) -> BTreeMap<String, String> {
        BTreeMap::from([
            ("installation_id".into(), self.installation_id.clone()),
            ("repository_id".into(), self.repository_id.clone()),
            ("head_sha".into(), self.head.clone()),
            ("base_sha".into(), self.base.clone()),
            ("candidate_sha".into(), self.candidate.clone()),
            ("project".into(), project.to_string()),
            ("environment".into(), environment.to_string()),
            ("destination".into(), destination.to_string()),
            ("state".into(), state.to_string()),
        ])
    }
}

/// A preview pipeline has no deploy, approval, gate, wait or policy stage.
/// Every stage is an automatic plan for the HubSpot environment.
pub fn validate_plan_only_pipeline(stages: &PipelineStages) -> Result<(), String> {
    if stages.is_empty() {
        return Err("preview pipeline has no plan stage".into());
    }
    for (id, definition) in stages {
        match &definition.config {
            StageConfig::Plan {
                environment,
                auto_approve: true,
                destroy: false,
                approval_policies,
                ..
            } if environment == "hubspot"
                && approval_policies.is_empty()
                && definition
                    .depends_on
                    .iter()
                    .all(|dep| stages.contains_key(dep)) =>
            {
                let _ = id;
            }
            _ => {
                return Err(
                    "pull request previews require a plan-only pipeline with automatic plans"
                        .into(),
                );
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::release_pipelines::StageDefinition;

    fn metadata() -> HashMap<String, String> {
        HashMap::from([
            (MARKER_KEY.into(), MARKER_VALUE.into()),
            (HEAD_KEY.into(), "a".repeat(40)),
            (BASE_KEY.into(), "b".repeat(40)),
            (CANDIDATE_KEY.into(), "c".repeat(40)),
            (INSTALLATION_KEY.into(), "182641193".into()),
            (REPOSITORY_KEY.into(), "1231994854".into()),
            (NUMBER_KEY.into(), "59".into()),
            (TARGET_BRANCH_KEY.into(), "main".into()),
        ])
    }

    #[test]
    fn callers_cannot_seed_a_preview_result_on_an_annotation() {
        let mut input = metadata();
        for field in ["state", "summary", "diff", "failure"] {
            input.insert(format!("forest_pr_plan_{field}"), "forged".into());
        }
        strip_plan_results(&mut input);
        assert_eq!(input, metadata());
    }

    #[test]
    fn ordinary_annotations_keep_the_normal_release_path() {
        assert_eq!(PullRequestPreview::from_metadata(&HashMap::new()), Ok(None));
    }

    #[test]
    fn preview_metadata_is_bounded_to_the_approved_route() {
        let preview = PullRequestPreview::from_metadata(&metadata())
            .unwrap()
            .unwrap();
        preview
            .validate_route("understory", "infrastructure-hubspot", "hubspot", "hubspot")
            .unwrap();
        for (org, project, destination, environment) in [
            ("other", "infrastructure-hubspot", "hubspot", "hubspot"),
            ("understory", "infrastructure-data", "hubspot", "hubspot"),
            ("understory", "infrastructure-hubspot", "prod", "hubspot"),
            ("understory", "infrastructure-hubspot", "hubspot", "dev"),
        ] {
            assert!(
                preview
                    .validate_route(org, project, destination, environment)
                    .is_err()
            );
        }
        let mut bad = metadata();
        bad.insert(HEAD_KEY.into(), "short".into());
        assert!(PullRequestPreview::from_metadata(&bad).is_err());
        let mut bad = metadata();
        bad.insert(NUMBER_KEY.into(), "0".into());
        assert!(PullRequestPreview::from_metadata(&bad).is_err());
        let mut bad = metadata();
        bad.insert(TARGET_BRANCH_KEY.into(), "release".into());
        assert!(PullRequestPreview::from_metadata(&bad).is_err());
    }

    #[test]
    fn preview_pipelines_cannot_approve_or_deploy() {
        let plan = StageDefinition {
            depends_on: vec![],
            config: StageConfig::Plan {
                environment: "hubspot".into(),
                auto_approve: true,
                destroy: false,
                approval_policies: vec![],
                approval_policy_mode: Default::default(),
                approvers: vec![],
            },
        };
        let stages = PipelineStages::from([("plan-hubspot".to_string(), plan.clone())]);
        validate_plan_only_pipeline(&stages).unwrap();

        let mut manual = plan.clone();
        if let StageConfig::Plan { auto_approve, .. } = &mut manual.config {
            *auto_approve = false;
        }
        assert!(
            validate_plan_only_pipeline(&PipelineStages::from([("plan-hubspot".into(), manual)]))
                .is_err()
        );
        let mut with_deploy = stages.clone();
        with_deploy.insert(
            "deploy-hubspot".into(),
            StageDefinition::deploy("hubspot", vec!["plan-hubspot".into()]),
        );
        assert!(validate_plan_only_pipeline(&with_deploy).is_err());
        let mut destroy = plan;
        if let StageConfig::Plan { destroy, .. } = &mut destroy.config {
            *destroy = true;
        }
        assert!(
            validate_plan_only_pipeline(&PipelineStages::from([("plan-hubspot".into(), destroy)]))
                .is_err()
        );
    }
}
