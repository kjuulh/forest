use std::collections::{BTreeMap, HashMap};

use forage_core::platform::{ApprovalState, Artifact};
use forage_ui::chrome::Chrome;
use forage_ui::format::urlencode;
use forage_ui::release::{DestinationRun, RunStatus, Stage};

use crate::views::models::project_href;

const TITLE_LIMIT: usize = 120;
const DESCRIPTION_LIMIT: usize = 800;

pub struct ReleasePage {
    pub chrome: Chrome,
    pub org: String,
    pub project: String,
    pub csrf_token: String,
    pub is_admin: bool,
    pub release: ReleaseDetails,
    pub summary: RunStatus,
    pub environments: Vec<String>,
    pub has_pipeline: bool,
    pub stages: Vec<Stage>,
    pub release_intent_id: String,
    pub policies: Vec<PolicyCheck>,
    pub destinations: Vec<DestinationRun>,
    pub configured_destinations: Vec<ConfiguredDestination>,
    pub has_release_intents: bool,
    pub spec: Option<String>,
    pub plan_js: String,
}

pub fn stages_done(stages: &[Stage]) -> usize {
    stages
        .iter()
        .filter(|s| s.status == RunStatus::Succeeded)
        .count()
}

pub fn policies_passed(policies: &[PolicyCheck]) -> usize {
    policies.iter().filter(|p| p.passed).count()
}

pub fn release_href(org: &str, project: &str, slug: &str) -> String {
    format!(
        "{}/releases/{}",
        project_href(org, project),
        urlencode(slug)
    )
}

pub fn plan_stage_href(org: &str, project: &str, stage_id: &str, action: &str) -> String {
    format!(
        "/api/orgs/{}/projects/{}/plan-stages/{}/{action}",
        urlencode(org),
        urlencode(project),
        urlencode(stage_id)
    )
}

pub struct ReleaseDetails {
    pub artifact_id: String,
    pub slug: String,
    pub proposed: bool,
    pub heading: String,
    pub full_title: String,
    pub description: Option<Excerpt>,
    pub version: Option<String>,
    pub branch: Option<String>,
    pub short_sha: Option<String>,
    pub source_type: Option<String>,
    pub source_user: Option<String>,
    pub created_at: String,
    pub commit_message: Option<String>,
    pub repo_url: Option<String>,
    pub source_email: Option<String>,
    pub run_url: Option<String>,
    pub web: Option<String>,
    pub pr: Option<String>,
    pub author: Option<Person>,
    /// Set only when it is somebody other than the author.
    pub committer: Option<Person>,
    pub pull_request: Option<PullRequest>,
    pub compare_url: Option<String>,
    pub actor: Option<String>,
}

impl ReleaseDetails {
    pub fn has_details(&self) -> bool {
        self.commit_message.is_some()
            || self.repo_url.is_some()
            || self.source_email.is_some()
            || self.run_url.is_some()
            || self.author.is_some()
            || self.committer.is_some()
            || self.pull_request.is_some()
            || self.compare_url.is_some()
            || self.actor.is_some()
    }
}

#[derive(PartialEq, Eq)]
pub struct Person {
    pub name: Option<String>,
    pub email: Option<String>,
    pub login: Option<String>,
}

impl Person {
    fn from_metadata(metadata: &BTreeMap<String, String>, role: &str) -> Option<Self> {
        let value = |field: &str| present(metadata.get(&format!("forest.commit.{role}_{field}")));
        let person = Self {
            name: value("name"),
            email: value("email"),
            login: value("login"),
        };
        (person.name.is_some() || person.email.is_some() || person.login.is_some())
            .then_some(person)
    }

    fn is(&self, other: &Self) -> bool {
        match (&self.login, &other.login) {
            (Some(a), Some(b)) => a == b,
            _ => self.name == other.name && self.email == other.email,
        }
    }

    pub fn identity(&self) -> Option<String> {
        match (&self.name, &self.email) {
            (Some(name), Some(email)) => Some(format!("{name} <{email}>")),
            (name, email) => name.clone().or_else(|| email.clone()),
        }
    }
}

pub struct PullRequest {
    pub label: String,
    pub href: Option<String>,
    pub author: Option<String>,
    pub branch: Option<String>,
}

impl PullRequest {
    fn from_metadata(metadata: &BTreeMap<String, String>) -> Option<Self> {
        let number: u64 = metadata.get("forest.pr.number")?.parse().ok()?;
        Some(Self {
            label: match present(metadata.get("forest.pr.title")) {
                Some(title) => format!("#{number} {title}"),
                None => format!("#{number}"),
            },
            href: https(metadata.get("forest.pr.url")),
            author: present(metadata.get("forest.pr.author")),
            branch: present(metadata.get("forest.pr.branch")),
        })
    }
}

/// Metadata is stored text, not a vetted link: only a plain `https://` URL becomes an `href`.
fn https(value: Option<&String>) -> Option<String> {
    value
        .filter(|url| {
            url.strip_prefix("https://").is_some_and(|rest| {
                !rest.is_empty()
                    && !rest.starts_with('/')
                    && !rest.chars().any(|c| {
                        c.is_control() || c.is_whitespace() || matches!(c, '"' | '<' | '>' | '\\')
                    })
            })
        })
        .cloned()
}

pub struct Excerpt {
    pub full: String,
    pub shown: String,
}

pub struct PolicyCheck {
    pub name: String,
    pub policy_type: String,
    pub passed: bool,
    pub reason: String,
    pub target_environment: String,
    pub approval: Option<ApprovalState>,
}

impl PolicyCheck {
    pub fn approval_state(&self) -> Option<&ApprovalState> {
        self.approval
            .as_ref()
            .filter(|_| self.policy_type == "approval")
    }
}

pub struct ConfiguredDestination {
    pub name: String,
    pub environment: String,
}

fn present(value: Option<&String>) -> Option<String> {
    value.filter(|v| !v.is_empty()).cloned()
}

fn truncate(text: &str, limit: usize) -> (String, bool) {
    let mut chars = text.chars();
    let shown: String = chars.by_ref().take(limit).collect();
    (shown, chars.next().is_some())
}

pub fn details(artifact: &Artifact, description_meta: &HashMap<String, String>) -> ReleaseDetails {
    let git = artifact.git_ref.as_ref();
    let source = artifact.source.as_ref();
    let commit_message = present(git.and_then(|r| r.commit_message.as_ref()));
    let metadata = &artifact.metadata;
    let author = Person::from_metadata(metadata, "author");
    let committer = Person::from_metadata(metadata, "committer")
        .filter(|committer| author.as_ref().is_none_or(|author| !committer.is(author)));

    let full_title = commit_message
        .clone()
        .filter(|_| !artifact.proposed)
        .unwrap_or_else(|| artifact.context.title.clone());
    let first_line = full_title.split('\n').next().unwrap_or_default();
    let (mut heading, cut) = truncate(first_line, TITLE_LIMIT);
    if cut || full_title.contains('\n') {
        heading.push('…');
    }

    let description = artifact
        .context
        .description
        .as_deref()
        .filter(|d| !d.is_empty() && !d.starts_with("Branch:"))
        .map(|d| {
            let (mut shown, cut) = truncate(d, DESCRIPTION_LIMIT);
            if cut {
                shown.push('…');
            }
            Excerpt {
                full: d.to_string(),
                shown,
            }
        });

    ReleaseDetails {
        artifact_id: artifact.artifact_id.clone(),
        slug: artifact.slug.clone(),
        proposed: artifact.proposed,
        heading,
        full_title,
        description,
        version: present(git.and_then(|r| r.version.as_ref())),
        branch: present(
            git.and_then(|r| r.branch.as_ref())
                .or(description_meta.get("branch")),
        ),
        short_sha: git
            .map(|r| r.commit_sha.chars().take(8).collect::<String>())
            .filter(|s| !s.is_empty()),
        source_type: present(
            source
                .and_then(|s| s.source_type.as_ref())
                .or(description_meta.get("source")),
        ),
        source_user: present(
            source
                .and_then(|s| s.user.as_ref())
                .or(description_meta.get("author")),
        ),
        created_at: artifact.created_at.clone(),
        commit_message,
        repo_url: present(git.and_then(|r| r.repo_url.as_ref())),
        source_email: present(source.and_then(|s| s.email.as_ref())),
        run_url: present(source.and_then(|s| s.run_url.as_ref())),
        web: present(artifact.context.web.as_ref()),
        pr: present(artifact.context.pr.as_ref()),
        author,
        committer,
        pull_request: PullRequest::from_metadata(metadata),
        compare_url: https(metadata.get("forest.commit.compare_url")),
        actor: present(metadata.get("forest.actor.login")),
    }
}

pub fn user_href(username: &str) -> String {
    format!("/users/{}", urlencode(username))
}

pub fn deploy_href(org: &str, project: &str) -> String {
    format!("{}/deploy", project_href(org, project))
}

pub fn logs_href(org: &str, project: &str, slug: &str) -> String {
    format!(
        "/api/orgs/{}/projects/{}/releases/{}/logs",
        urlencode(org),
        urlencode(project),
        urlencode(slug)
    )
}
