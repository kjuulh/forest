//! Immutable proposal identity on an ordinary release annotation.

use std::collections::{BTreeMap, HashMap};
use std::num::NonZeroU64;

pub const GITHUB_SOURCE: &str = "forest_github_source";
pub const MARKER_KEY: &str = "forest_pr_preview";
pub const MARKER_VALUE: &str = "proposed";
pub const NUMBER_KEY: &str = "forest_pr_number";
pub const PLAN_STATE_KEY: &str = "forest_pr_plan_state";
pub const PLAN_SUMMARY_KEY: &str = "forest_pr_plan_summary";
pub const PLAN_DIFF_KEY: &str = "forest_pr_plan_diff";
pub const PLAN_FAILURE_KEY: &str = "forest_pr_plan_failure";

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
    pub number: String,
}

impl PullRequestPreview {
    /// A historical marker also means plan-only, never an ordinary release.
    pub fn from_metadata(metadata: &HashMap<String, String>) -> Result<Option<Self>, String> {
        if !metadata.contains_key(MARKER_KEY) {
            return Ok(None);
        }
        let number = metadata
            .get(NUMBER_KEY)
            .and_then(|n| n.parse::<NonZeroU64>().ok())
            .ok_or_else(|| format!("a pull request requires a positive {NUMBER_KEY}"))?;
        Ok(Some(Self {
            number: number.to_string(),
        }))
    }

    pub fn event_metadata(
        &self,
        project: &str,
        environment: &str,
        destination: &str,
        state: &str,
    ) -> BTreeMap<String, String> {
        BTreeMap::from([
            ("project".into(), project.into()),
            ("environment".into(), environment.into()),
            ("destination".into(), destination.into()),
            ("state".into(), state.into()),
        ])
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn metadata() -> HashMap<String, String> {
        HashMap::from([
            (MARKER_KEY.into(), MARKER_VALUE.into()),
            (NUMBER_KEY.into(), "4".into()),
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
    fn proposals_need_only_a_positive_pull_request_number() {
        let mut input = metadata();
        assert_eq!(
            PullRequestPreview::from_metadata(&input)
                .unwrap()
                .unwrap()
                .number,
            "4"
        );
        for invalid in ["0", "", "pr", "-1"] {
            input.insert(NUMBER_KEY.into(), invalid.into());
            assert!(PullRequestPreview::from_metadata(&input).is_err());
        }
    }
}
