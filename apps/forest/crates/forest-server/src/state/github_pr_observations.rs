use std::{num::NonZeroU64, str::FromStr};

use anyhow::Context;
use forest_features::commands::record_github_pr_observation::RecordGithubPrObservation;
use forest_persistence::repositories::github_pr_observations::RepositoryScope;

use super::State;
use crate::repositories::organisations::OrganisationRepositoryState;

#[derive(Clone, Debug)]
pub struct GithubPrObservationScope {
    organisation: String,
    installation_id: NonZeroU64,
    repository_id: NonZeroU64,
    pr_number: NonZeroU64,
}

impl FromStr for GithubPrObservationScope {
    type Err = &'static str;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        const FORMAT: &str = "FOREST_GITHUB_PR_OBSERVATION_SCOPE must be <organisation>:<installation-id>:<repository-id>:<pr-number>";
        let mut fields = value.splitn(4, ':');
        let organisation = fields
            .next()
            .filter(|name| !name.is_empty() && *name == name.trim())
            .ok_or(FORMAT)?;
        let mut next_id = || {
            fields
                .next()
                .and_then(|value| value.parse::<NonZeroU64>().ok())
                .ok_or(FORMAT)
        };
        let installation_id = next_id()?;
        let repository_id = next_id()?;
        if [installation_id, repository_id]
            .iter()
            .any(|id| i64::try_from(id.get()).is_err())
        {
            return Err(
                "FOREST_GITHUB_PR_OBSERVATION_SCOPE installation and repository IDs must fit a positive signed 64-bit integer",
            );
        }
        Ok(Self {
            organisation: organisation.into(),
            installation_id,
            repository_id,
            pr_number: next_id()?,
        })
    }
}

impl State {
    pub(crate) async fn github_pr_observation_feature(
        &self,
    ) -> anyhow::Result<Option<RecordGithubPrObservation>> {
        let Some(binding) = &self.config.github_pr_observation_scope else {
            return Ok(None);
        };
        let org = self
            .organisation_repository()
            .get_organisation_by_name(&self.db, &binding.organisation)
            .await
            .context("resolve organisation for FOREST_GITHUB_PR_OBSERVATION_SCOPE")?
            .context("FOREST_GITHUB_PR_OBSERVATION_SCOPE names an unregistered organisation")?;
        Ok(Some(RecordGithubPrObservation::new(
            self.db.clone(),
            RepositoryScope {
                organisation_id: org.id,
                installation_id: binding.installation_id,
                repository_id: binding.repository_id,
            },
            binding.pr_number,
        )))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scope_must_name_one_tenant_and_exact_positive_ids() {
        assert!(
            "understory:182641193:1231994854:59"
                .parse::<GithubPrObservationScope>()
                .is_ok()
        );
        for invalid in [
            "",
            ":7:47:59",
            " understory:7:47:59",
            "understory:0:47:59",
            "understory:7:9223372036854775808:59",
            "understory:7:47:0",
            "understory:7:47",
            "understory:7:47:59:60",
        ] {
            assert!(
                invalid.parse::<GithubPrObservationScope>().is_err(),
                "accepted {invalid:?}"
            );
        }
    }
}
