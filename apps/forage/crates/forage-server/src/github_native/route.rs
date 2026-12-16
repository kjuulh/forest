use forage_core::integrations::github_pr::{ForestId, RepositoryTarget};
use forage_grpc::{Destination, Project, ReleasePipeline, pipeline_stage::Config};
use serde::Deserialize;
use sha2::{Digest, Sha256};
use uuid::Uuid;

use super::intake::{Observation, repository_target};

pub(super) const PUSH: &str = "github_native_push";
pub(super) const PREVIEW: &str = "github_pr_preview";
pub(super) const DESTINATION: &str = "forest_native_destination";
const SOURCE: &str = "forest_github_source";
const PROJECT_ID: &str = "forest_release_project_id";

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct GitHubSource {
    project: String,
    repository: String,
    repository_id: u64,
    installation_id: i64,
    branch: String,
    #[serde(default)]
    includes: Vec<String>,
    exclude: Option<String>,
}

pub(super) struct Route<'a> {
    source: GitHubSource,
    pub organisation: &'a str,
    pub destination: &'a str,
    pub environment: &'a str,
    pub project_id: &'a str,
    pub repository: RepositoryTarget,
    pub fingerprint: String,
    pub source_sha256: String,
}

impl<'a> Route<'a> {
    pub fn from_destination(d: &'a Destination, org: &str, observed: &Observation) -> Option<Self> {
        Self::configured(d, org).filter(|route| {
            route.source.installation_id == observed.installation
                && route.source.repository_id == observed.repository
                && route.source.repository.eq_ignore_ascii_case(&observed.name)
                && route.source.branch == observed.branch
        })
    }

    pub fn configured(d: &'a Destination, org: &str) -> Option<Self> {
        if d.organisation != org
            || !slug(&d.name)
            || !slug(&d.environment)
            || !d.r#type.as_ref().is_some_and(|t| {
                t.organisation == "forest" && t.name == "terraform" && t.version == 1
            })
        {
            return None;
        }
        let raw = d.metadata.get(SOURCE)?;
        let project_id = d.metadata.get(PROJECT_ID)?;
        let id = Uuid::try_parse(project_id).ok()?;
        if id.is_nil() || id.to_string() != *project_id {
            return None;
        }
        let source: GitHubSource = serde_json::from_str(raw).ok()?;
        ForestId::new(&source.project).ok()?;
        if !source
            .includes
            .iter()
            .all(|path| forest_manifest::native_asset::allowed_path(path))
            || source
                .exclude
                .as_deref()
                .is_some_and(|path| !forest_manifest::native_asset::allowed_path(path))
        {
            return None;
        }
        let repository = repository_target(
            source.installation_id,
            source.repository_id,
            &source.repository,
        )?;
        let identity =
            serde_json::to_vec(&(&d.organisation, &d.environment, &d.name, project_id, raw))
                .ok()?;
        Some(Self {
            source,
            organisation: &d.organisation,
            environment: &d.environment,
            destination: &d.name,
            project_id,
            repository,
            fingerprint: format!("{:x}", Sha256::digest(identity)),
            source_sha256: format!("{:x}", Sha256::digest(raw)),
        })
    }

    pub fn project(&self) -> Project {
        Project {
            organisation: self.organisation.into(),
            project: self.source.project.clone(),
            ..Default::default()
        }
    }

    pub fn project_name(&self) -> &str {
        &self.source.project
    }
    pub fn branch(&self) -> &str {
        &self.source.branch
    }
    pub fn includes(&self) -> &[String] {
        &self.source.includes
    }
    pub fn exclude(&self) -> Option<&str> {
        self.source.exclude.as_deref()
    }

    pub fn repository_url(&self) -> String {
        format!("https://github.com/{}", self.source.repository)
    }

    pub fn allows(&self, preview: bool, pipelines: &[ReleasePipeline]) -> bool {
        let preview_name = preview.then(|| format!("{}-preview", self.destination));
        let name = preview_name.as_deref().unwrap_or(self.destination);
        let mut matching = pipelines.iter().filter(|p| p.name == name);
        let Some(p) = matching.next() else {
            return false;
        };
        if !p.enabled || matching.next().is_some() || p.stages.len() != if preview { 1 } else { 2 }
        {
            return false;
        }
        let plan_id = format!("plan-{}", self.destination);
        if !p.stages.iter().any(|s| s.id == plan_id && s.depends_on.is_empty()
            && matches!(&s.config, Some(Config::Plan(plan)) if plan.environment == self.environment
                && plan.auto_approve == preview && !plan.destroy)) {
            return false;
        }
        preview || p.stages.iter().any(|s| s.id == format!("deploy-{}", self.destination)
            && s.depends_on == [plan_id.as_str()]
            && matches!(&s.config, Some(Config::Deploy(deploy)) if deploy.environment == self.environment))
    }
}

fn slug(s: &str) -> bool {
    !s.is_empty()
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
}
