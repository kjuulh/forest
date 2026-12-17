//! Immutable GitHub tree reads for the native producer. No checkout or manifest evaluation.

use std::collections::{BTreeMap, BTreeSet};

use forest_manifest::native_asset;
use futures_util::{StreamExt, TryStreamExt, stream};

use super::*;

mod metadata;

pub(super) use metadata::lenient;
pub(crate) use metadata::{Account, CommitDetails, PrDetails};

const MAX_PACKAGE_BYTES: usize = 4 * 1024 * 1024;
const MAX_FILES: usize = 512;
const LOCK: &str = ".terraform.lock.hcl";

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) struct NativeRevision {
    pub base: CommitSha,
    pub head: CommitSha,
    pub candidate: CommitSha,
}

pub(crate) enum PrRevision {
    Current(NativeRevision, Box<PrDetails>),
    Pending,
    Ineligible,
}

#[derive(Deserialize)]
struct Activity {
    before: String,
    after: String,
    activity_type: String,
    actor: Option<ActivityActor>,
}

#[derive(Deserialize)]
struct ActivityActor {
    login: String,
}

pub(crate) struct TipPush {
    pub before: CommitSha,
    pub actor: Option<String>,
}

#[derive(Deserialize)]
struct Comparison {
    status: String,
}

#[derive(Deserialize)]
struct LiveRepository {
    id: u64,
    full_name: String,
    owner: RepositoryId,
}

#[derive(Deserialize)]
struct Branch {
    name: String,
    protected: bool,
    commit: ObjectId,
}

impl Branch {
    fn protected_tip(self, expected: &str) -> Result<Option<CommitSha>, GitHubAnnotationError> {
        if self.name != expected || !self.protected {
            return Ok(None);
        }
        parse_sha(&self.commit.sha).map(Some)
    }
}

pub(crate) struct NativeContents<'a>(AnnotationSession<'a>);

type SourceFiles = Vec<(String, Vec<u8>)>;

impl GitHubApp {
    pub(crate) async fn native_contents(
        &self,
        repository: &RepositoryTarget,
        owner_id: u64,
    ) -> Result<Option<NativeContents<'_>>, GitHubAnnotationError> {
        let session = self
            .repository_session(repository, Permission::ContentsRead)
            .await?;
        let contents = NativeContents(session);
        Ok(contents
            .repository_matches(repository, owner_id)
            .await?
            .then_some(contents))
    }

    pub(crate) async fn native_pr_revision(
        &self,
        target: &PrTarget,
        branch: &str,
        base_tip: CommitSha,
    ) -> Result<PrRevision, GitHubAnnotationError> {
        let session = self
            .repository_session(target.repository(), Permission::PullRequestsRead)
            .await?;
        let mut contents = None;
        let path = format!("pulls/{}", target.number());
        let mut delays = [1, 2, 4, 8, 16, 30].into_iter();
        let (selection, details, base) = loop {
            let pr: PullRequest = session.get_pr_object(&path).await?;
            if pr.base.git_ref != branch {
                return Ok(PrRevision::Ineligible);
            }
            let details = pr.details();
            match pr.select(target)? {
                Ok(selection) => {
                    if contents.is_none() {
                        contents = Some(
                            self.repository_session(target.repository(), Permission::ContentsRead)
                                .await?,
                        );
                    }
                    let contents = contents.as_ref().expect("opened above");
                    match merge_base(contents, &selection, base_tip).await? {
                        Merge::Ready(base) => break (selection, details, base),
                        Merge::Diverged => return Ok(PrRevision::Pending),
                        Merge::Older => {}
                    }
                }
                Err(ManifestUnavailable::MergePending) => {}
                Err(_) => return Ok(PrRevision::Ineligible),
            }
            let Some(delay) = delays.next() else {
                return Ok(PrRevision::Pending);
            };
            tokio::time::sleep(std::time::Duration::from_secs(delay)).await;
        };
        Ok(PrRevision::Current(
            NativeRevision {
                base,
                head: selection.head,
                candidate: selection.candidate,
            },
            Box::new(details),
        ))
    }
}

enum Merge {
    Ready(CommitSha),
    /// GitHub still reports, or has not yet stored, the merge of an older head.
    Older,
    Diverged,
}

async fn merge_base(
    contents: &AnnotationSession<'_>,
    selection: &Selection,
    base_tip: CommitSha,
) -> Result<Merge, GitHubAnnotationError> {
    let merge = match contents.git_commit(selection.candidate).await {
        Err(GitHubAnnotationError::Rejected(StatusCode::NOT_FOUND)) => return Ok(Merge::Older),
        merge => merge?,
    };
    let [base, head] = merge.parents.as_slice() else {
        return Ok(Merge::Diverged);
    };
    if parse_sha(&head.sha)? != selection.head {
        return Ok(Merge::Older);
    }
    let base = parse_sha(&base.sha)?;
    // A retargeted pull request can briefly keep a merge with its old
    // base. Only a commit the protected branch contains may be the base.
    if base != base_tip {
        let behind: Comparison = contents
            .get_pr_object(&format!(
                "compare/{}...{}",
                base.as_str(),
                base_tip.as_str()
            ))
            .await?;
        if behind.status != "ahead" {
            return Ok(Merge::Diverged);
        }
    }
    Ok(Merge::Ready(base))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum PullState {
    Open {
        head: CommitSha,
    },
    Merged {
        head: CommitSha,
        merge: CommitSha,
    },
    /// Closed without merging, another base branch, or a foreign head.
    Other,
}

impl PullRequest {
    fn state_on(
        &self,
        repository: u64,
        branch: Option<&str>,
    ) -> Result<PullState, GitHubAnnotationError> {
        if !has_repo(&self.base, repository) {
            return Err(GitHubAnnotationError::InvalidResponse);
        }
        if branch.is_some_and(|branch| self.base.git_ref != branch)
            || !has_repo(&self.head, repository)
        {
            return Ok(PullState::Other);
        }
        let head = parse_sha(&self.head.sha)?;
        Ok(match (self.state.as_str(), self.merged) {
            ("open", _) => PullState::Open { head },
            ("closed", Some(true)) => PullState::Merged {
                head,
                merge: parse_sha(
                    self.merge_commit_sha
                        .as_deref()
                        .ok_or(GitHubAnnotationError::InvalidResponse)?,
                )?,
            },
            ("closed", _) => PullState::Other,
            _ => return Err(GitHubAnnotationError::InvalidResponse),
        })
    }
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) struct PreparedPreviewPull {
    pub head: CommitSha,
    pub branch: String,
    /// Rechecking the same pair does not require rereading the immutable commit.
    pub test_merge: Option<(CommitSha, CommitSha)>,
}

impl GitHubApp {
    /// Resolve a prepared proposal against the named pull under the repository's
    /// installation. A fork head is valid for publication: we do not read or
    /// execute it here, and all writes remain in the base repository.
    pub(crate) async fn prepared_preview_pull(
        &self,
        repository: &RepositoryTarget,
        number: u64,
        candidate: CommitSha,
    ) -> Result<Option<PreparedPreviewPull>, GitHubAnnotationError> {
        let session = self
            .repository_session(repository, Permission::PullRequestsRead)
            .await?;
        let pr: PullRequest = match session.get_pr_object(&format!("pulls/{number}")).await {
            Err(GitHubAnnotationError::Rejected(StatusCode::NOT_FOUND)) => return Ok(None),
            result => result?,
        };
        if pr.number != number || !has_repo(&pr.base, repository.repository_id()) {
            return Err(GitHubAnnotationError::InvalidResponse);
        }
        if pr.state != "open" || pr.merged == Some(true) {
            return Ok(None);
        }
        let head = parse_sha(&pr.head.sha)?;
        let test_merge = if pr.mergeable == Some(false) {
            None
        } else {
            pr.merge_commit_sha
                .as_deref()
                .map(|sha| {
                    Ok::<_, GitHubAnnotationError>((parse_sha(sha)?, parse_sha(&pr.base.sha)?))
                })
                .transpose()?
        };
        if candidate != head && test_merge.is_none_or(|(merge, _)| candidate != merge) {
            return Ok(None);
        }
        if pr.base.git_ref.is_empty()
            || pr.base.git_ref.len() > 1024
            || pr.base.git_ref.chars().any(char::is_control)
        {
            return Err(GitHubAnnotationError::InvalidResponse);
        }
        Ok(Some(PreparedPreviewPull {
            head,
            branch: pr.base.git_ref,
            test_merge,
        }))
    }

    /// The PR endpoint can briefly name the previous test merge. Check both
    /// parents before trusting it; an exact PR head needs no contents access.
    pub(crate) async fn prepared_preview_has_parents(
        &self,
        repository: &RepositoryTarget,
        candidate: CommitSha,
        pull: &PreparedPreviewPull,
    ) -> Result<bool, GitHubAnnotationError> {
        if candidate == pull.head {
            return Ok(true);
        }
        let Some((merge, base)) = pull.test_merge else {
            return Ok(false);
        };
        if candidate != merge {
            return Ok(false);
        }
        let session = self
            .repository_session(repository, Permission::ContentsRead)
            .await?;
        match session.git_commit(candidate).await {
            Err(GitHubAnnotationError::Rejected(StatusCode::NOT_FOUND)) => Ok(false),
            commit => commit?.has_parents(base, pull.head),
        }
    }

    pub(crate) async fn native_preview_head(
        &self,
        repository: &RepositoryTarget,
        number: u64,
        branch: &str,
        candidate: CommitSha,
    ) -> Result<Option<CommitSha>, GitHubAnnotationError> {
        let session = self
            .repository_session(repository, Permission::PullRequestsRead)
            .await?;
        let pr: PullRequest = session.get_pr_object(&format!("pulls/{number}")).await?;
        if pr.number != number {
            return Err(GitHubAnnotationError::InvalidResponse);
        }
        let PullState::Open { head } = pr.state_on(repository.repository_id(), Some(branch))?
        else {
            return Ok(None);
        };
        Ok((pr.merge_commit_sha.as_deref() == Some(candidate.as_str())).then_some(head))
    }

    /// GitHub may briefly report a previous test merge alongside a new PR head.
    pub(crate) async fn native_preview_has_head(
        &self,
        repository: &RepositoryTarget,
        candidate: CommitSha,
        head: CommitSha,
    ) -> Result<bool, GitHubAnnotationError> {
        let session = self
            .repository_session(repository, Permission::ContentsRead)
            .await?;
        let commit = session.git_commit(candidate).await?;
        let [_, second] = commit.parents.as_slice() else {
            return Ok(false);
        };
        Ok(parse_sha(&second.sha)? == head)
    }

    /// The one pull request GitHub merged as exactly this commit. A commit
    /// that several pull requests claim stays unlinked.
    pub(crate) async fn native_merged_pull(
        &self,
        repository: &RepositoryTarget,
        merge: CommitSha,
        branch: Option<&str>,
    ) -> Result<Option<(u64, CommitSha)>, GitHubAnnotationError> {
        let session = self
            .repository_session(repository, Permission::PullRequestsRead)
            .await?;
        let listed: Vec<PullRequest> = session
            .get_pr_object(&format!("commits/{}/pulls?per_page=100", merge.as_str()))
            .await?;
        let mut claimed = listed.iter().filter(|pr| {
            pr.state == "closed"
                && pr
                    .merge_commit_sha
                    .as_deref()
                    .is_some_and(|sha| sha.eq_ignore_ascii_case(merge.as_str()))
        });
        let (Some(candidate), None) = (claimed.next(), claimed.next()) else {
            return Ok(None);
        };
        let number = candidate.number;
        let pr: PullRequest = session.get_pr_object(&format!("pulls/{number}")).await?;
        if pr.number != number {
            return Err(GitHubAnnotationError::InvalidResponse);
        }
        Ok(match pr.state_on(repository.repository_id(), branch)? {
            PullState::Merged {
                head,
                merge: confirmed,
            } if confirmed == merge => Some((number, head)),
            _ => None,
        })
    }
}

#[derive(Deserialize)]
struct MetadataToken {
    token: String,
}

impl GitHubApp {
    /// A repository of this installation by name. `None` when the installation
    /// cannot see it or it now belongs to another owner.
    pub(crate) async fn installation_repository(
        &self,
        installation_id: u64,
        owner: &str,
        name: &str,
    ) -> Result<Option<RepositoryTarget>, GitHubAnnotationError> {
        let Ok(named) = RepositoryTarget::new(installation_id, 1, owner.into(), name.into()) else {
            return Ok(None);
        };
        let client = client_for(&self.api_base)?;
        let request = github_headers(client.post(format!(
            "{}/app/installations/{installation_id}/access_tokens",
            self.api_base
        )))
        .bearer_auth(self.app_jwt())
        .json(&serde_json::json!({"permissions": {"metadata": "read"}}));
        let token: MetadataToken = read_bounded_json(
            read_response(request, StatusCode::CREATED).await?,
            MAX_RECORD_BYTES,
        )
        .await?;
        let request = github_headers(client.get(format!(
            "{}/repos/{}/{}",
            self.api_base,
            urlencoding::encode(named.owner()),
            urlencoding::encode(named.name())
        )))
        .bearer_auth(token.token);
        let live: LiveRepository = match read_response(request, StatusCode::OK).await {
            Err(GitHubAnnotationError::Rejected(StatusCode::NOT_FOUND)) => return Ok(None),
            response => read_bounded_json(response?, MAX_RECORD_BYTES).await?,
        };
        if !live
            .full_name
            .eq_ignore_ascii_case(&format!("{}/{}", named.owner(), named.name()))
        {
            return Ok(None);
        }
        Ok(RepositoryTarget::new(installation_id, live.id, owner.into(), name.into()).ok())
    }
}

impl NativeContents<'_> {
    pub(crate) async fn repository_matches(
        &self,
        expected: &RepositoryTarget,
        owner_id: u64,
    ) -> Result<bool, GitHubAnnotationError> {
        let response = read_response(
            self.0.request(Method::GET, &self.0.repo_path),
            StatusCode::OK,
        )
        .await?;
        let live: LiveRepository = read_bounded_json(response, MAX_RECORD_BYTES).await?;
        Ok(live.owner.id.get() == owner_id
            && live.id == expected.repository_id()
            && live.full_name.eq_ignore_ascii_case(&format!(
                "{}/{}",
                expected.owner(),
                expected.name()
            )))
    }

    pub(crate) async fn protected_tip(
        &self,
        branch: &str,
    ) -> Result<Option<CommitSha>, GitHubAnnotationError> {
        let live: Branch = match self
            .0
            .get_pr_object(&format!("branches/{}", urlencoding::encode(branch)))
            .await
        {
            Err(GitHubAnnotationError::Rejected(StatusCode::NOT_FOUND)) => return Ok(None),
            result => result?,
        };
        live.protected_tip(branch)
    }

    /// The branch's newest activity, when it is a non-forced update to `tip`.
    pub(crate) async fn tip_push(
        &self,
        branch: &str,
        tip: CommitSha,
    ) -> Result<Option<TipPush>, GitHubAnnotationError> {
        let activity: Vec<Activity> = self
            .0
            .get_pr_object(&format!(
                "activity?ref={}&per_page=1",
                urlencoding::encode(&format!("refs/heads/{branch}"))
            ))
            .await?;
        let Some(newest) = activity.into_iter().next() else {
            return Ok(None);
        };
        if !matches!(
            newest.activity_type.as_str(),
            "push" | "pr_merge" | "merge_queue_merge"
        ) || parse_sha(&newest.after)? != tip
            || newest.before.bytes().all(|b| b == b'0')
        {
            return Ok(None);
        }
        Ok(Some(TipPush {
            before: parse_sha(&newest.before)?,
            actor: newest.actor.map(|actor| actor.login),
        }))
    }

    /// `revision` requires an actual two-parent test merge, not a head SHA or cached candidate.
    pub(crate) async fn package(
        &self,
        sha: CommitSha,
        revision: Option<NativeRevision>,
        exclude: Option<&str>,
    ) -> Result<Option<SourceFiles>, GitHubAnnotationError> {
        let commit = self.0.git_commit(sha).await?;
        if let Some(revision) = revision
            && (revision.candidate != sha || !commit.has_parents(revision.base, revision.head)?)
        {
            return Ok(None);
        }
        let tree_id = parse_sha(&commit.tree.sha)?;
        let tree: Tree = self
            .0
            .get_pr_object(&format!("git/trees/{}?recursive=1", tree_id.as_str()))
            .await?;
        let files = select_files(tree, tree_id, exclude)?;
        let mut total = 0;
        let files = stream::iter(files)
            .map(|(path, oid)| async move {
                let blob: Blob = self
                    .0
                    .get_pr_object(&format!("git/blobs/{}", oid.as_str()))
                    .await?;
                let bytes = decode_source_blob(blob, oid, &path)?;
                Ok((path, bytes))
            })
            .buffer_unordered(8)
            .try_filter_map(|(path, bytes)| {
                total += bytes.len();
                std::future::ready(if total <= MAX_PACKAGE_BYTES {
                    Ok(Some((path, bytes)))
                } else {
                    Err(GitHubAnnotationError::InvalidResponse)
                })
            })
            .try_collect()
            .await?;
        Ok(Some(files))
    }
}

fn decode_source_blob(
    blob: Blob,
    oid: CommitSha,
    path: &str,
) -> Result<Vec<u8>, GitHubAnnotationError> {
    let limit = if path.ends_with(".zip") {
        native_asset::MAX_ZIP_BYTES
    } else {
        // The wire codec applies its binary limit after classifying the bytes.
        MAX_PACKAGE_BYTES
    };
    blob.decode_bytes(oid, limit)
}

fn configuration(path: &str) -> bool {
    [".tf", ".tf.json", ".tofu", ".tofu.json"]
        .iter()
        .any(|ext| path.ends_with(ext))
}

fn select_files(
    tree: Tree,
    id: CommitSha,
    exclude: Option<&str>,
) -> Result<BTreeMap<String, CommitSha>, GitHubAnnotationError> {
    let invalid = GitHubAnnotationError::InvalidResponse;
    check_sha(&tree.sha, id)?;
    if tree.truncated {
        return Err(invalid);
    }
    let mut files = BTreeMap::new();
    let mut aliases = BTreeSet::new();
    for entry in tree.tree {
        let path = &entry.path;
        if path.to_ascii_lowercase().ends_with("forest/config.json") {
            return Err(invalid);
        }
        if exclude.is_some_and(|prefix| {
            path == prefix
                || path
                    .strip_prefix(prefix)
                    .is_some_and(|rest| rest.starts_with('/'))
        }) {
            continue;
        }
        // Git trees are recursive; directories are not payloads. Symlinks and submodules
        // must never silently stand in for source or an explicitly included asset.
        if entry.kind == "tree" {
            continue;
        }
        if !native_asset::allowed_path(path) {
            if configuration(path)
                || path.contains('\\')
                || path.split('/').any(|part| matches!(part, "" | "." | ".."))
            {
                return Err(invalid);
            }
            continue;
        }
        if entry.kind != "blob"
            || !(entry.mode == "100644" || (entry.mode == "100755" && !path.ends_with(".zip")))
            || !aliases.insert(path.to_ascii_lowercase())
        {
            return Err(invalid);
        }
        files.insert(entry.path, parse_sha(&entry.sha)?);
        if files.len() > MAX_FILES {
            return Err(invalid);
        }
    }
    if !files.contains_key(LOCK)
        || !files
            .keys()
            .any(|path| !path.contains('/') && configuration(path))
    {
        return Err(invalid);
    }
    Ok(files)
}

#[cfg(test)]
mod tests;
