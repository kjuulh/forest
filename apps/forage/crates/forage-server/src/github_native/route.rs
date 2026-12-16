use forage_core::integrations::github_pr::{ForestId, RepositoryTarget};
use forage_grpc::{Destination, Project};
use serde::Deserialize;

use super::intake::{Observation, repository_target};

pub(super) const PUSH: &str = "github_push";
pub(super) const PREVIEW: &str = "github_pull_request";
pub(super) const PR_NUMBER: &str = "forest_pr_number";
const SOURCE: &str = "forest_github_source";

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct GitHubSource {
    project: String,
    repository: String,
    repository_id: u64,
    installation_id: Option<i64>,
    branch: String,
    #[serde(default, rename = "includes")]
    _legacy_includes: Vec<String>,
    exclude: Option<String>,
}

pub(super) struct Route<'a> {
    source: GitHubSource,
    pub organisation: &'a str,
    pub destination: &'a str,
    pub environment: &'a str,
    pub repository: RepositoryTarget,
}

impl<'a> Route<'a> {
    pub fn from_destination(d: &'a Destination, org: &str, observed: &Observation) -> Option<Self> {
        Self::configured(d, org, |_, configured| {
            configured
                .is_none_or(|id| id == observed.installation)
                .then_some(observed.installation)
        })
        .filter(|route| {
            route.source.repository_id == observed.repository
                && route.source.repository.eq_ignore_ascii_case(&observed.name)
                && route.source.branch == observed.branch
        })
    }

    pub fn configured(
        d: &'a Destination,
        org: &str,
        bound_installation: impl FnOnce(&str, Option<i64>) -> Option<i64>,
    ) -> Option<Self> {
        if d.organisation != org
            || !slug(&d.name)
            || !slug(&d.environment)
            || !d.r#type.as_ref().is_some_and(|t| {
                t.organisation == "forest" && t.name == "terraform" && t.version == 1
            })
        {
            return None;
        }
        let source: GitHubSource = serde_json::from_str(d.metadata.get(SOURCE)?).ok()?;
        ForestId::new(&source.project).ok()?;
        if source
            .exclude
            .as_deref()
            .is_some_and(|path| !forest_manifest::native_asset::allowed_path(path))
        {
            return None;
        }
        let (owner, _) = source.repository.split_once('/')?;
        let installation = bound_installation(owner, source.installation_id)?;
        let repository = repository_target(installation, source.repository_id, &source.repository)?;
        Some(Self {
            source,
            organisation: &d.organisation,
            environment: &d.environment,
            destination: &d.name,
            repository,
        })
    }

    pub fn project_name(&self) -> &str {
        &self.source.project
    }

    pub fn project(&self) -> Project {
        Project {
            organisation: self.organisation.into(),
            project: self.source.project.clone(),
            ..Default::default()
        }
    }

    pub fn branch(&self) -> &str {
        &self.source.branch
    }
    pub fn exclude(&self) -> Option<&str> {
        self.source.exclude.as_deref()
    }

    pub fn repository_url(&self) -> String {
        format!("https://github.com/{}", self.source.repository)
    }
}

fn slug(s: &str) -> bool {
    !s.is_empty()
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
}
