//! Read only the configured PR and the pilot's GitHub Actions validation job.
//! A webhook can wake this read, but its check ID is not a trusted pin.

use forage_core::integrations::github_pr::{CommitSha, ValidationStatus};

use super::*;

pub const VALIDATION_APP_ID: NonZeroU64 = NonZeroU64::new(15368).unwrap();
pub const VALIDATION_CHECK_NAME: &str = "Format and validate";
const MAX_RECORD_BYTES: usize = 1024 * 1024;
const VALIDATION_PAGE_SIZE: usize = 25;

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct ValidationSpec {
    /// Independent, trusted configuration only. Do not copy a webhook hint here.
    pub check_id: Option<NonZeroU64>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ValidationRead {
    Available(ValidationStatus),
    Unavailable(ValidationUnavailable),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ValidationUnavailable {
    Closed,
    UntrustedHead,
    Stale,
}

impl GitHubApp {
    pub fn annotation_app_id(&self) -> Result<NonZeroU64, GitHubAnnotationError> {
        self.app_id
            .parse()
            .map_err(|_| GitHubAnnotationError::InvalidAppId)
    }

    /// Observations do not establish the PR head. Resolve the configured PR
    /// from GitHub and accept only an open PR whose base and head are bound here.
    pub async fn current_validation_target(
        &self,
        repository: &RepositoryTarget,
        number: NonZeroU64,
    ) -> Result<Option<PrTarget>, GitHubAnnotationError> {
        let Ok(head) = self.fetch_validation_head(repository, number.get()).await? else {
            return Ok(None);
        };
        PrTarget::new(repository.clone(), number.get(), head, 1)
            .map(Some)
            .map_err(|_| GitHubAnnotationError::InvalidResponse)
    }

    /// Recheck the exact expected PR head before reading checks. This yields
    /// only status, not the GitHub output, workflow logs, or provider URLs.
    pub async fn read_validation(
        &self,
        target: &PrTarget,
        spec: ValidationSpec,
    ) -> Result<ValidationRead, GitHubAnnotationError> {
        let repository = target.repository();
        let head = match self
            .fetch_validation_head(repository, target.number())
            .await?
        {
            Ok(head) => {
                CommitSha::parse(&head).map_err(|_| GitHubAnnotationError::InvalidResponse)?
            }
            Err(reason) => return Ok(ValidationRead::Unavailable(reason)),
        };
        if head.as_str() != target.head_sha() {
            return Ok(ValidationRead::Unavailable(ValidationUnavailable::Stale));
        }
        let checks = self
            .repository_session(repository, Permission::ChecksRead)
            .await?;
        let run = match spec.check_id {
            Some(id) => checks.pinned_validation_run(target, id).await?,
            None => checks.unique_validation_run(target).await?,
        };
        Ok(ValidationRead::Available(
            run.map_or(ValidationStatus::Pending, |run| run.result()),
        ))
    }

    async fn fetch_validation_head(
        &self,
        repository: &RepositoryTarget,
        number: u64,
    ) -> Result<Result<String, ValidationUnavailable>, GitHubAnnotationError> {
        let session = self
            .repository_session(repository, Permission::PullRequestsRead)
            .await?;
        let request = session.request(Method::GET, &format!("{}/pulls/{number}", session.repo_path));
        let pr: CurrentPull = read_bounded_json(
            read_response(request, StatusCode::OK).await?,
            MAX_RECORD_BYTES,
        )
        .await?;
        let repo = repository.repository_id();
        if pr.number.get() != number || !same_repo(pr.base.repo.as_ref(), repo) {
            return Err(GitHubAnnotationError::InvalidResponse);
        }
        match pr.state.as_str() {
            "open" => {}
            "closed" => return Ok(Err(ValidationUnavailable::Closed)),
            _ => return Err(GitHubAnnotationError::InvalidResponse),
        }
        if !same_repo(pr.head.repo.as_ref(), repo) {
            return Ok(Err(ValidationUnavailable::UntrustedHead));
        }
        Ok(Ok(pr.head.sha))
    }
}

impl AnnotationSession<'_> {
    async fn pinned_validation_run(
        &self,
        target: &PrTarget,
        id: NonZeroU64,
    ) -> Result<Option<ValidationRun>, GitHubAnnotationError> {
        let request = self.request(Method::GET, &format!("{}/check-runs/{id}", self.repo_path));
        let response = match read_response(request, StatusCode::OK).await {
            Ok(response) => response,
            Err(GitHubAnnotationError::Rejected(StatusCode::NOT_FOUND)) => return Ok(None),
            Err(err) => return Err(err),
        };
        let run: ValidationRun = read_bounded_json(response, MAX_RECORD_BYTES).await?;
        if run.id != id {
            return Err(GitHubAnnotationError::InvalidResponse);
        }
        Ok(run.matches(target).then_some(run))
    }

    async fn unique_validation_run(
        &self,
        target: &PrTarget,
    ) -> Result<Option<ValidationRun>, GitHubAnnotationError> {
        // Request all attempts. Picking the first or relying on GitHub's
        // `latest` filter could hide a same-head rerun and publish stale success.
        let path = format!(
            "{}/commits/{}/check-runs",
            self.repo_path,
            target.head_sha()
        );
        let response = read_response(
            self.request(Method::GET, &path)
                .query(&[("check_name", VALIDATION_CHECK_NAME), ("filter", "all")])
                .query(&[("per_page", VALIDATION_PAGE_SIZE)]),
            StatusCode::OK,
        )
        .await?;
        let has_next = has_next_link(response.headers())?;
        let page: ValidationPage = read_bounded_json(response, MAX_RECORD_BYTES).await?;
        let count = page.check_runs.len();
        if count > VALIDATION_PAGE_SIZE || count > page.total_count {
            return Err(GitHubAnnotationError::InvalidResponse);
        }
        if has_next || count < page.total_count {
            // This pilot deliberately never follows a second checks page.
            return Ok(None);
        }
        let mut matching = page
            .check_runs
            .into_iter()
            .filter(|run| run.matches(target));
        let candidate = matching.next();
        if matching.next().is_some() {
            return Ok(None);
        }
        Ok(candidate)
    }
}

#[derive(Deserialize)]
struct CurrentPull {
    number: NonZeroU64,
    state: String,
    base: PullRepository,
    head: CurrentHead,
}

#[derive(Deserialize)]
struct CurrentHead {
    sha: String,
    repo: Option<RepositoryId>,
}

#[derive(Deserialize)]
struct PullRepository {
    repo: Option<RepositoryId>,
}

fn same_repo(repo: Option<&RepositoryId>, expected: u64) -> bool {
    repo.is_some_and(|repo| repo.id.get() == expected)
}

#[derive(Deserialize)]
struct RepositoryId {
    id: NonZeroU64,
}

#[derive(Deserialize)]
struct ValidationPage {
    total_count: usize,
    check_runs: Vec<ValidationRun>,
}

#[derive(Deserialize)]
struct AssociatedPull {
    number: NonZeroU64,
    base: PullRepository,
    head: PullRepository,
}

#[derive(Deserialize)]
struct ValidationRun {
    id: NonZeroU64,
    app: Option<AppRef>,
    name: String,
    head_sha: String,
    pull_requests: Vec<AssociatedPull>,
    status: String,
    conclusion: Option<String>,
}

impl ValidationRun {
    fn matches(&self, target: &PrTarget) -> bool {
        let repo = target.repository().repository_id();
        self.app
            .as_ref()
            .is_some_and(|app| app.id == VALIDATION_APP_ID)
            && self.name == VALIDATION_CHECK_NAME
            && self.head_sha.eq_ignore_ascii_case(target.head_sha())
            && self.pull_requests.iter().any(|pull| {
                pull.number.get() == target.number()
                    && same_repo(pull.base.repo.as_ref(), repo)
                    && same_repo(pull.head.repo.as_ref(), repo)
            })
    }

    fn result(&self) -> ValidationStatus {
        match (self.status.as_str(), self.conclusion.as_deref()) {
            ("completed", Some("success")) => ValidationStatus::Success,
            ("completed", Some("failure")) => ValidationStatus::Failure,
            _ => ValidationStatus::Pending,
        }
    }
}
