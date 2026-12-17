//! Scoped PR annotation effects. The caller owns consent, binding checks,
//! one-writer fencing and reconciliation after an ambiguous write.

use std::collections::BTreeMap;
use std::num::NonZeroU64;

use forage_core::integrations::github_pr::{
    CheckConclusion, CheckPhase, CheckState, CommitSha, PrTarget, RenderedAnnotation,
    RepositoryTarget,
};
use reqwest::header::HeaderValue;
use reqwest::{Client, Method, RequestBuilder, StatusCode};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};

use super::GitHubApp;

mod attempts;
pub mod pr_inputs;
mod transport;
pub mod validation;

pub use transport::{GitHubAnnotationError, RateLimit, RateLimitKind};
use transport::{
    client_for, github_headers, has_next_link, mutate, read_bounded_json, read_json, read_response,
};

const PAGE_SIZE: usize = 100;
const MAX_PAGES: usize = 5;

#[derive(Clone, Copy)]
enum Permission {
    PullRequestsWrite,
    ChecksWrite,
    ChecksRead,
    PullRequestsRead,
    ContentsRead,
    DeploymentsWrite,
}

impl Permission {
    fn key(self) -> &'static str {
        match self {
            Self::PullRequestsRead | Self::PullRequestsWrite => "pull_requests",
            Self::ChecksRead | Self::ChecksWrite => "checks",
            Self::ContentsRead => "contents",
            Self::DeploymentsWrite => "deployments",
        }
    }

    fn access(self) -> &'static str {
        match self {
            Self::PullRequestsRead | Self::ChecksRead | Self::ContentsRead => "read",
            Self::PullRequestsWrite | Self::ChecksWrite | Self::DeploymentsWrite => "write",
        }
    }

    fn accepts(self, permissions: &BTreeMap<String, String>) -> bool {
        let required = self.key();
        permissions
            .get(required)
            .is_some_and(|value| value == self.access())
            && permissions
                .iter()
                .all(|(key, value)| key == required || (key == "metadata" && value == "read"))
    }
}

#[derive(Deserialize)]
struct InstallationToken {
    token: String,
    expires_at: chrono::DateTime<chrono::Utc>,
    permissions: BTreeMap<String, String>,
    repositories: Vec<TokenRepository>,
}

#[derive(Deserialize)]
struct TokenRepository {
    id: NonZeroU64,
    full_name: String,
}

impl InstallationToken {
    fn into_authorization(
        self,
        repo: &RepositoryTarget,
        permission: Permission,
    ) -> Result<HeaderValue, GitHubAnnotationError> {
        let [token_repo] = self.repositories.as_slice() else {
            return Err(GitHubAnnotationError::InvalidResponse);
        };
        if token_repo.id.get() != repo.repository_id()
            || !token_repo.full_name.eq_ignore_ascii_case(&format!(
                "{}/{}",
                repo.owner(),
                repo.name()
            ))
            || !permission.accepts(&self.permissions)
        {
            return Err(GitHubAnnotationError::InvalidResponse);
        }
        if self.expires_at <= chrono::Utc::now()
            || self.token.is_empty()
            || !self.token.bytes().all(|b| b.is_ascii_graphic())
        {
            return Err(GitHubAnnotationError::InvalidResponse);
        }
        let mut auth = HeaderValue::from_str(&format!("Bearer {}", self.token))
            .map_err(|_| GitHubAnnotationError::InvalidResponse)?;
        auth.set_sensitive(true);
        Ok(auth)
    }
}

struct AnnotationSession<'a> {
    client: &'static Client,
    api_base: &'a str,
    app_id: NonZeroU64,
    // The header is marked sensitive at construction and never logged.
    auth: HeaderValue,
    repo_path: String,
}

impl GitHubApp {
    #[cfg(test)]
    async fn upsert_pr_comment(
        &self,
        target: &PrTarget,
        rendered: &RenderedAnnotation<'_>,
    ) -> Result<NonZeroU64, GitHubAnnotationError> {
        self.upsert_guarded_pr_comment(target, rendered, async || Ok(true))
            .await
    }

    /// A completed check is the durable selection for this generation. Its
    /// output is only a comparison key, never input to a comment body.
    pub(crate) async fn completed_rollout_summary(
        &self,
        target: &PrTarget,
    ) -> Result<Option<String>, GitHubAnnotationError> {
        let session = self
            .repository_session(target.repository(), Permission::ChecksRead)
            .await?;
        let found = session
            .find_check(target.head_sha(), &target.external_id())
            .await?;
        Ok(found
            .map(|(_, run)| run)
            .filter(|run| run.status == "completed")
            .and_then(|run| run.output?.summary))
    }

    pub(crate) async fn publish_rollout<F: Future<Output = Result<bool, GitHubAnnotationError>>>(
        &self,
        target: &PrTarget,
        rendered: &RenderedAnnotation<'_>,
        rerun: Option<NonZeroU64>,
        guard: impl Fn() -> F,
    ) -> Result<(), GitHubAnnotationError> {
        let check = self
            .upsert_guarded_pr_check(target, rendered, rerun, async || guard().await)
            .await;
        match check {
            Ok(_) => {}
            Err(
                GitHubAnnotationError::CompletedCheck | GitHubAnnotationError::PermissionDenied,
            ) if rendered.phase() == CheckPhase::Preview => {}
            Err(error) => return Err(error),
        }
        // A preview can gain another destination after its informational check
        // has completed. Its sticky comment remains mutable.
        self.upsert_guarded_pr_comment(target, rendered, async || guard().await)
            .await?;
        match check {
            Err(GitHubAnnotationError::CompletedCheck) => Ok(()),
            result => result.map(|_| ()),
        }
    }

    /// Check consent and the target after all provider lookups, just before
    /// writing the sticky issue comment. GitHub has no atomic head precondition.
    pub async fn upsert_guarded_pr_comment(
        &self,
        target: &PrTarget,
        rendered: &RenderedAnnotation<'_>,
        before_write: impl AsyncFnOnce() -> Result<bool, GitHubAnnotationError>,
    ) -> Result<NonZeroU64, GitHubAnnotationError> {
        let session = self
            .annotation_session(target, rendered, Permission::PullRequestsWrite)
            .await?;
        let issue_path = format!("{}/issues/{}", session.repo_path, target.number());
        let issue_url = format!("{}{issue_path}", session.api_base);
        let comments_path = format!("{issue_path}/comments");
        let marker = target.comment_marker();
        let found = session
            .find_comment(&comments_path, &issue_url, &marker)
            .await?;
        let body = rendered.comment_body();
        let (request, expected_status, expected_id) = match found {
            Some(found) if found.body == body => return Ok(found.id),
            Some(found) => (
                session.request(
                    Method::PATCH,
                    &format!("{}/issues/comments/{}", session.repo_path, found.id),
                ),
                StatusCode::OK,
                Some(found.id),
            ),
            None => (
                session.request(Method::POST, &comments_path),
                StatusCode::CREATED,
                None,
            ),
        };
        if !before_write().await? {
            return Err(GitHubAnnotationError::StalePublication);
        }
        let posted: IssueComment = mutate(
            request.json(&serde_json::json!({"body": body})),
            expected_status,
        )
        .await?;
        if expected_id.is_some_and(|id| id != posted.id)
            || !posted.belongs_to(&issue_url)
            || !posted.owned_by(session.app_id, &marker)
            || posted.body != body
        {
            return Err(GitHubAnnotationError::AmbiguousWrite);
        }
        Ok(posted.id)
    }

    #[cfg(test)]
    async fn upsert_pr_check(
        &self,
        target: &PrTarget,
        rendered: &RenderedAnnotation<'_>,
    ) -> Result<NonZeroU64, GitHubAnnotationError> {
        self.upsert_guarded_pr_check(target, rendered, None, async || Ok(true))
            .await
    }

    /// Publish only the latest attempt of this App's exact head and generation.
    async fn upsert_guarded_pr_check(
        &self,
        target: &PrTarget,
        rendered: &RenderedAnnotation<'_>,
        rerun: Option<NonZeroU64>,
        before_write: impl AsyncFnOnce() -> Result<bool, GitHubAnnotationError>,
    ) -> Result<NonZeroU64, GitHubAnnotationError> {
        let session = self
            .annotation_session(target, rendered, Permission::ChecksWrite)
            .await?;
        let mut external_id = target.external_id();
        let head = target.head_sha();
        let desired = CheckOutput::from_rendered(rendered);
        let check_path = format!("{}/check-runs", session.repo_path);
        let found = session.find_check(head, &external_id).await?;
        let action = attempts::select(found, &mut external_id, &desired, rendered.phase(), rerun)?;
        let (request, status, expected_id) = match action {
            attempts::Action::Unchanged(id) => return Ok(id),
            attempts::Action::Update(id) => {
                let request = session.request(Method::PATCH, &format!("{check_path}/{id}"));
                (request.json(&desired), StatusCode::OK, Some(id))
            }
            attempts::Action::Create => {
                let request = session.request(Method::POST, &check_path).json(&NewCheck {
                    head_sha: head,
                    name: &rendered.check_name(),
                    external_id: &external_id,
                    update: &desired,
                });
                (request, StatusCode::CREATED, None)
            }
        };
        if !before_write().await? {
            return Err(GitHubAnnotationError::StalePublication);
        }
        let posted: CheckRun = mutate(request, status).await?;
        if expected_id.is_some_and(|id| id != posted.id)
            || !posted.owned_by(session.app_id, head, &external_id)
            || !posted.matches_output(&desired)
        {
            return Err(GitHubAnnotationError::AmbiguousWrite);
        }
        Ok(posted.id)
    }

    /// A check on a released commit itself. GitHub does not reopen a completed
    /// check, so a release that moves on after one gets a further attempt.
    pub(crate) async fn upsert_commit_check(
        &self,
        repository: &RepositoryTarget,
        sha: CommitSha,
        check: &CommitCheck<'_>,
    ) -> Result<(), GitHubAnnotationError> {
        self.upsert_guarded_commit_check(repository, sha, check, async || Ok(true))
            .await
    }

    pub(crate) async fn upsert_guarded_commit_check(
        &self,
        repository: &RepositoryTarget,
        sha: CommitSha,
        check: &CommitCheck<'_>,
        before_write: impl AsyncFnOnce() -> Result<bool, GitHubAnnotationError>,
    ) -> Result<(), GitHubAnnotationError> {
        let session = self
            .repository_session(repository, Permission::ChecksWrite)
            .await?;
        let desired = CheckOutput {
            status: check.status,
            conclusion: check.conclusion,
            details_url: Some(check.details_url),
            output: OutputText {
                title: check.title,
                summary: check.summary,
            },
        };
        let path = format!("{}/check-runs", session.repo_path);
        let mut external_id = check.external_id.to_owned();
        let request = match session.find_check(sha.as_str(), check.external_id).await? {
            Some((_, run)) if run.matches_output(&desired) => return Ok(()),
            Some((attempt, run)) if run.status == "completed" => {
                let next = attempt
                    .checked_add(1)
                    .ok_or(GitHubAnnotationError::InvalidResponse)?;
                external_id.push_str(&format!("/attempt/{next}"));
                None
            }
            Some((_, run)) => Some(
                session
                    .request(Method::PATCH, &format!("{path}/{}", run.id))
                    .json(&desired),
            ),
            None => None,
        };
        let (request, status) = match request {
            Some(request) => (request, StatusCode::OK),
            None => (
                session.request(Method::POST, &path).json(&NewCheck {
                    head_sha: sha.as_str(),
                    name: check.name,
                    external_id: &external_id,
                    update: &desired,
                }),
                StatusCode::CREATED,
            ),
        };
        if !before_write().await? {
            return Err(GitHubAnnotationError::StalePublication);
        }
        let _: CheckRun = mutate(request, status).await?;
        Ok(())
    }

    /// The deployment of one commit to one environment and its latest status.
    pub(crate) async fn upsert_deployment(
        &self,
        repository: &RepositoryTarget,
        sha: CommitSha,
        deployment: &CommitDeployment<'_>,
    ) -> Result<(), GitHubAnnotationError> {
        let session = self
            .repository_session(repository, Permission::DeploymentsWrite)
            .await?;
        let path = format!("{}/deployments", session.repo_path);
        let listed: Vec<Deployment> = read_bounded_json(
            read_response(
                session.request(Method::GET, &path).query(&[
                    ("sha", sha.as_str()),
                    ("environment", deployment.environment),
                    ("task", deployment.task),
                    ("per_page", "20"),
                ]),
                StatusCode::OK,
            )
            .await?,
            1024 * 1024,
        )
        .await?;
        let id = match listed.first() {
            Some(found) => found.id,
            None => {
                let created: Deployment = mutate(
                    session
                        .request(Method::POST, &path)
                        .json(&serde_json::json!({
                            "ref": sha.as_str(),
                            "task": deployment.task,
                            "environment": deployment.environment,
                            "description": deployment.description,
                            "auto_merge": false,
                            "required_contexts": [],
                        })),
                    StatusCode::CREATED,
                )
                .await?;
                created.id
            }
        };
        let statuses = format!("{path}/{id}/statuses");
        let latest: Vec<DeploymentStatus> = read_bounded_json(
            read_response(
                session
                    .request(Method::GET, &statuses)
                    .query(&[("per_page", "1")]),
                StatusCode::OK,
            )
            .await?,
            1024 * 1024,
        )
        .await?;
        if latest.first().is_some_and(|s| s.state == deployment.state) {
            return Ok(());
        }
        let _: DeploymentStatus = mutate(
            session
                .request(Method::POST, &statuses)
                .json(&serde_json::json!({
                    "state": deployment.state,
                    "log_url": deployment.url,
                    "environment_url": deployment.url,
                    "description": deployment.description,
                    "auto_inactive": false,
                })),
            StatusCode::CREATED,
        )
        .await?;
        Ok(())
    }

    async fn annotation_session<'a>(
        &'a self,
        target: &PrTarget,
        rendered: &RenderedAnnotation<'_>,
        permission: Permission,
    ) -> Result<AnnotationSession<'a>, GitHubAnnotationError> {
        if rendered.target() != target {
            return Err(GitHubAnnotationError::RenderTargetMismatch);
        }
        self.repository_session(target.repository(), permission)
            .await
    }

    async fn repository_session<'a>(
        &'a self,
        repo: &RepositoryTarget,
        permission: Permission,
    ) -> Result<AnnotationSession<'a>, GitHubAnnotationError> {
        let app_id = self.annotation_app_id()?;
        let client = client_for(&self.api_base)?;
        let scope = permission.key();
        let token_path = format!(
            "/app/installations/{}/access_tokens",
            repo.installation_id()
        );
        let request = github_headers(client.post(format!("{}{token_path}", self.api_base)))
            .bearer_auth(self.app_jwt())
            .json(&serde_json::json!({
                "repository_ids": [repo.repository_id()],
                "permissions": { (scope): permission.access() }
            }));
        let token: InstallationToken = read_bounded_json(
            read_response(request, StatusCode::CREATED).await?,
            64 * 1024,
        )
        .await?;
        let auth = token.into_authorization(repo, permission)?;
        Ok(AnnotationSession {
            client,
            api_base: &self.api_base,
            app_id,
            auth,
            repo_path: format!(
                "/repos/{}/{}",
                urlencoding::encode(repo.owner()),
                urlencoding::encode(repo.name())
            ),
        })
    }
}

impl AnnotationSession<'_> {
    fn request(&self, method: Method, path: &str) -> RequestBuilder {
        github_headers(
            self.client
                .request(method, format!("{}{path}", self.api_base)),
        )
        .header(reqwest::header::AUTHORIZATION, self.auth.clone())
    }

    async fn find_comment(
        &self,
        path: &str,
        issue_url: &str,
        marker: &str,
    ) -> Result<Option<IssueComment>, GitHubAnnotationError> {
        scan_pages(
            self,
            path,
            &[],
            |entries: Vec<IssueComment>| (entries, None),
            |comment| {
                if !comment.belongs_to(issue_url) {
                    return Err(GitHubAnnotationError::InvalidResponse);
                }
                Ok(comment.owned_by(self.app_id, marker).then_some(comment))
            },
        )
        .await
    }

    async fn find_check(
        &self,
        head: &str,
        external_id: &str,
    ) -> Result<Option<(u64, CheckRun)>, GitHubAnnotationError> {
        // Parallel heads and re-requests can share a name. GitHub's "latest"
        // filter and page order are not authoritative for this generation.
        let mut latest = None;
        let path = format!("{}/commits/{head}/check-runs", self.repo_path);
        scan_pages(
            self,
            &path,
            &[("filter", "all")],
            |page: CheckPage| (page.check_runs, Some(page.total_count)),
            |run| {
                attempts::consider(&mut latest, run, self.app_id, head, external_id)?;
                Ok(None)
            },
        )
        .await?;
        Ok(latest)
    }
}

#[derive(Deserialize)]
struct AppRef {
    id: NonZeroU64,
}

#[derive(Deserialize)]
struct IssueComment {
    id: NonZeroU64,
    issue_url: String,
    body: String,
    performed_via_github_app: Option<AppRef>,
}

impl IssueComment {
    fn belongs_to(&self, issue_url: &str) -> bool {
        self.issue_url.eq_ignore_ascii_case(issue_url)
    }

    fn owned_by(&self, app_id: NonZeroU64, marker: &str) -> bool {
        self.performed_via_github_app
            .as_ref()
            .is_some_and(|app| app.id == app_id)
            && self.body.lines().any(|line| line == marker)
    }
}

#[derive(Deserialize)]
struct CheckRun {
    id: NonZeroU64,
    head_sha: String,
    #[serde(deserialize_with = "nullable")]
    external_id: Option<String>,
    #[serde(deserialize_with = "nullable")]
    app: Option<AppRef>,
    status: String,
    #[serde(deserialize_with = "nullable")]
    conclusion: Option<String>,
    details_url: Option<String>,
    output: Option<PublishedOutput>,
}

#[derive(Deserialize)]
struct PublishedOutput {
    title: Option<String>,
    summary: Option<String>,
}

fn nullable<'de, D: serde::Deserializer<'de>, T: Deserialize<'de>>(
    data: D,
) -> Result<Option<T>, D::Error> {
    Option::deserialize(data)
}

impl CheckRun {
    fn owned_by(&self, app_id: NonZeroU64, head_sha: &str, external_id: &str) -> bool {
        self.app.as_ref().is_some_and(|app| app.id == app_id)
            && self.head_sha == head_sha
            && self.external_id.as_deref() == Some(external_id)
    }

    fn matches_output(&self, desired: &CheckOutput<'_>) -> bool {
        self.status == desired.status
            && self.conclusion.as_deref() == desired.conclusion
            && desired
                .details_url
                .is_none_or(|url| self.details_url.as_deref() == Some(url))
            && self.output.as_ref().is_some_and(|output| {
                output.title.as_deref() == Some(desired.output.title)
                    && output.summary.as_deref() == Some(desired.output.summary)
            })
    }
}

pub(crate) struct CommitCheck<'a> {
    pub name: &'a str,
    pub external_id: &'a str,
    pub status: &'static str,
    pub conclusion: Option<&'static str>,
    pub title: &'a str,
    pub summary: &'a str,
    pub details_url: &'a str,
}

pub(crate) struct CommitDeployment<'a> {
    pub environment: &'a str,
    /// Tells one Forest project's deployments from another's in the same environment.
    pub task: &'a str,
    pub state: &'static str,
    pub description: &'a str,
    pub url: &'a str,
}

#[derive(Deserialize)]
struct Deployment {
    id: u64,
}

#[derive(Deserialize)]
struct DeploymentStatus {
    state: String,
}

#[derive(Serialize)]
struct NewCheck<'a> {
    head_sha: &'a str,
    name: &'a str,
    external_id: &'a str,
    #[serde(flatten)]
    update: &'a CheckOutput<'a>,
}

#[derive(Serialize)]
struct CheckOutput<'a> {
    status: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    conclusion: Option<&'static str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    details_url: Option<&'a str>,
    output: OutputText<'a>,
}

#[derive(Serialize)]
struct OutputText<'a> {
    title: &'a str,
    summary: &'a str,
}

impl<'a> CheckOutput<'a> {
    fn from_rendered(rendered: &'a RenderedAnnotation<'_>) -> Self {
        let (status, conclusion) = match rendered.check_state() {
            // A merge can race the first preview publication. Use the same
            // wire outcome whether the check is new, pending or completed.
            // Forest still distinguishes ongoing work from a sealed result.
            CheckState::InProgress if rendered.phase() == CheckPhase::Merged => {
                ("completed", Some("neutral"))
            }
            CheckState::InProgress => ("in_progress", None),
            CheckState::Completed(conclusion) => (
                "completed",
                Some(match conclusion {
                    CheckConclusion::Success => "success",
                    CheckConclusion::Failure => "failure",
                    CheckConclusion::Neutral => "neutral",
                    CheckConclusion::Cancelled => "cancelled",
                }),
            ),
        };
        Self {
            status,
            conclusion,
            details_url: rendered.details_url(),
            output: OutputText {
                title: rendered.check_title(),
                summary: rendered.check_summary(),
            },
        }
    }
}

#[derive(Deserialize)]
struct CheckPage {
    total_count: usize,
    check_runs: Vec<CheckRun>,
}

async fn scan_pages<T, P: DeserializeOwned>(
    session: &AnnotationSession<'_>,
    path: &str,
    query: &[(&str, &str)],
    unpack: impl Fn(P) -> (Vec<T>, Option<usize>),
    mut select: impl FnMut(T) -> Result<Option<T>, GitHubAnnotationError>,
) -> Result<Option<T>, GitHubAnnotationError> {
    let mut seen = 0;
    for page in 1..=MAX_PAGES {
        let request = session
            .request(Method::GET, path)
            .query(query)
            .query(&[("per_page", PAGE_SIZE), ("page", page)]);
        let response = read_response(request, StatusCode::OK).await?;
        let next = has_next_link(response.headers())?;
        let (entries, total_count) = unpack(read_json(response).await?);
        let count = entries.len();
        seen += count;
        if count > PAGE_SIZE || total_count.is_some_and(|total| total < seen) {
            return Err(GitHubAnnotationError::InvalidResponse);
        }
        for entry in entries {
            if let Some(entry) = select(entry)? {
                return Ok(Some(entry));
            }
        }
        if !next && total_count.map_or(count < PAGE_SIZE, |total| total == seen) {
            return Ok(None);
        }
    }
    Err(GitHubAnnotationError::ReconciliationLimit)
}

#[cfg(test)]
mod tests;
