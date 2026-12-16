//! GitHub release metadata, including the verified merge association. Display
//! values are raw: sanitise and bound them before storing, and do not log them.

use serde::Deserializer;

use super::*;

#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
pub(crate) struct Account {
    pub login: String,
    pub id: u64,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct Person {
    pub name: Option<String>,
    pub email: Option<String>,
    pub account: Option<Account>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct CommitDetails {
    pub message: String,
    pub author: Person,
    pub committer: Person,
    pub first_parent: Option<CommitSha>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct PrDetails {
    pub number: u64,
    pub title: Option<String>,
    pub author: Option<Account>,
    pub branch: Option<String>,
}

/// Reads any unexpected shape as absent: a display field never invalidates a response.
pub(in super::super) fn lenient<'de, D, T>(deserializer: D) -> Result<Option<T>, D::Error>
where
    D: Deserializer<'de>,
    T: DeserializeOwned,
{
    let value = serde_json::Value::deserialize(deserializer)?;
    Ok(serde_json::from_value(value).ok())
}

#[derive(Deserialize)]
struct RepositoryCommit {
    sha: String,
    #[serde(default, deserialize_with = "lenient")]
    commit: Option<GitCommit>,
    #[serde(default, deserialize_with = "lenient")]
    author: Option<Account>,
    #[serde(default, deserialize_with = "lenient")]
    committer: Option<Account>,
    #[serde(default, deserialize_with = "lenient")]
    parents: Option<Vec<ObjectId>>,
}

#[derive(Deserialize)]
struct GitCommit {
    #[serde(default, deserialize_with = "lenient")]
    message: Option<String>,
    #[serde(default, deserialize_with = "lenient")]
    author: Option<Signature>,
    #[serde(default, deserialize_with = "lenient")]
    committer: Option<Signature>,
}

#[derive(Default, Deserialize)]
struct Signature {
    #[serde(default, deserialize_with = "lenient")]
    name: Option<String>,
    #[serde(default, deserialize_with = "lenient")]
    email: Option<String>,
}

impl RepositoryCommit {
    fn details(self) -> CommitDetails {
        let commit = self.commit.unwrap_or(GitCommit {
            message: None,
            author: None,
            committer: None,
        });
        let person = |signature: Option<Signature>, account| {
            let signature = signature.unwrap_or_default();
            Person {
                name: signature.name,
                email: signature.email,
                account,
            }
        };
        CommitDetails {
            message: commit.message.unwrap_or_default(),
            author: person(commit.author, self.author),
            committer: person(commit.committer, self.committer),
            first_parent: self
                .parents
                .and_then(|parents| CommitSha::parse(&parents.first()?.sha).ok()),
        }
    }
}

#[derive(Deserialize)]
struct AssociatedPull {
    #[serde(default, deserialize_with = "lenient")]
    number: Option<u64>,
    #[serde(default, deserialize_with = "lenient")]
    merge_commit_sha: Option<String>,
    #[serde(default, deserialize_with = "lenient")]
    merged_at: Option<String>,
    #[serde(default, deserialize_with = "lenient")]
    title: Option<String>,
    #[serde(default, deserialize_with = "lenient")]
    user: Option<Account>,
    #[serde(default, deserialize_with = "lenient")]
    base: Option<AssociatedRef>,
    #[serde(default, deserialize_with = "lenient")]
    head: Option<AssociatedRef>,
}

#[derive(Deserialize)]
struct AssociatedRef {
    #[serde(rename = "ref")]
    git_ref: String,
    #[serde(default, deserialize_with = "lenient")]
    repo: Option<RepositoryId>,
}

fn merged_as(
    pulls: Vec<AssociatedPull>,
    repository: &RepositoryTarget,
    branch: &str,
    sha: CommitSha,
) -> Result<Option<PrDetails>, GitHubAnnotationError> {
    let mut merged = pulls.into_iter().filter(|pull| {
        pull.merged_at.is_some()
            && pull.merge_commit_sha.as_deref() == Some(sha.as_str())
            && pull.base.as_ref().is_some_and(|base| {
                base.git_ref == branch
                    && base
                        .repo
                        .as_ref()
                        .is_some_and(|repo| repo.id.get() == repository.repository_id())
            })
    });
    let Some(pull) = merged.next() else {
        return Ok(None);
    };
    if merged.next().is_some() {
        return Err(GitHubAnnotationError::InvalidResponse);
    }
    Ok(Some(PrDetails {
        number: pull
            .number
            .filter(|number| *number > 0)
            .ok_or(GitHubAnnotationError::InvalidResponse)?,
        title: pull.title,
        author: pull.user,
        branch: pull.head.map(|head| head.git_ref),
    }))
}

/// Only a rate limit leaves a display read. The producer drops a release on a permanent
/// GitHub refusal and retries anything else until the delivery expires; missing display
/// metadata must do neither.
fn display_only<T>(
    read: Result<Option<T>, GitHubAnnotationError>,
) -> Result<Option<T>, GitHubAnnotationError> {
    match read {
        Err(
            GitHubAnnotationError::Rejected(_)
            | GitHubAnnotationError::PermissionDenied
            | GitHubAnnotationError::InvalidResponse
            | GitHubAnnotationError::Transport,
        ) => Ok(None),
        read => read,
    }
}

impl PullRequest {
    pub(super) fn details(&self) -> PrDetails {
        PrDetails {
            number: self.number,
            title: self.title.clone(),
            author: self.user.clone(),
            branch: Some(self.head.git_ref.clone()),
        }
    }
}

impl GitHubApp {
    /// `None` unless exactly one pull request merged into `branch` as `sha`,
    /// and whenever GitHub refuses the read.
    pub(crate) async fn native_merged_pull_request(
        &self,
        repository: &RepositoryTarget,
        branch: &str,
        sha: CommitSha,
    ) -> Result<Option<PrDetails>, GitHubAnnotationError> {
        let read = async {
            let session = self
                .repository_session(repository, Permission::PullRequestsRead)
                .await?;
            let pulls: Vec<AssociatedPull> = session
                .get_pr_object(&format!("commits/{}/pulls", sha.as_str()))
                .await?;
            if let Some(pull) = merged_as(pulls, repository, branch, sha)? {
                return Ok(Some(pull));
            }
            // The commit association can lag behind a fresh merge. Look for
            // the same exact merge on the base branch, not in commit text.
            let Ok(recent) = session
                .get_pr_object(&format!(
                    "pulls?state=closed&base={}&sort=updated&direction=desc&per_page=10",
                    urlencoding::encode(branch)
                ))
                .await
            else {
                // An unavailable fallback must not stop the push's manual plan.
                return Ok(None);
            };
            merged_as(recent, repository, branch, sha)
        };
        display_only(read.await)
    }
}

impl NativeContents<'_> {
    /// Asks for one changed file per page so a large diff stays inside the record bound.
    /// Empty when GitHub refuses the read or one patch still exceeds the bound.
    pub(crate) async fn commit_details(
        &self,
        sha: CommitSha,
    ) -> Result<CommitDetails, GitHubAnnotationError> {
        let read = async {
            let commit: RepositoryCommit = self
                .0
                .get_pr_object(&format!("commits/{}?per_page=1", sha.as_str()))
                .await?;
            check_sha(&commit.sha, sha)?;
            Ok(Some(commit.details()))
        };
        Ok(display_only(read.await)?.unwrap_or_default())
    }
}
