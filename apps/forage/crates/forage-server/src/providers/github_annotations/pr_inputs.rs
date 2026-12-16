//! Fetch immutable PR manifests and HubSpot plan inputs. This proves GitHub
//! object identity only, not project binding, consent, code trust or admission.

use base64::{Engine, engine::general_purpose::STANDARD};
use forage_core::integrations::github_pr::CommitSha;
use serde::de::DeserializeOwned;

use super::*;

const MAX_RECORD_BYTES: usize = 1024 * 1024;
const MAX_MANIFEST_BYTES: usize = 256 * 1024;

pub mod hubspot_plan_source;
pub(crate) mod native;

pub enum ManifestRead {
    Unavailable(ManifestUnavailable),
    Ready(PinnedManifests),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ManifestUnavailable {
    Closed,
    UntrustedHead,
    MergePending,
    MergeConflict,
    Stale,
}

/// Private manifest bodies. Do not log, publish or run commands from them.
/// `None` means a complete pinned root tree proved the file absent.
pub struct PinnedManifests {
    selection: Selection,
    base_manifest: Option<String>,
    candidate_manifest: CandidateManifest,
}

enum CandidateManifest {
    Same,
    Different(Option<String>),
}

impl PinnedManifests {
    pub fn target_branch(&self) -> &str {
        &self.selection.target_branch
    }
    pub fn base(&self) -> CommitSha {
        self.selection.base
    }
    pub fn head(&self) -> CommitSha {
        self.selection.head
    }
    pub fn candidate(&self) -> CommitSha {
        self.selection.candidate
    }
    pub fn base_manifest(&self) -> Option<&str> {
        self.base_manifest.as_deref()
    }
    pub fn candidate_manifest(&self) -> Option<&str> {
        match &self.candidate_manifest {
            CandidateManifest::Same => self.base_manifest(),
            CandidateManifest::Different(manifest) => manifest.as_deref(),
        }
    }
}

#[derive(Deserialize)]
struct PullRequest {
    number: u64,
    state: String,
    base: PullRef,
    head: PullRef,
    mergeable: Option<bool>,
    merged: Option<bool>,
    merge_commit_sha: Option<String>,
    #[serde(default)]
    title: Option<String>,
    #[serde(default, deserialize_with = "native::lenient")]
    user: Option<native::Account>,
}

#[derive(Deserialize)]
struct PullRef {
    #[serde(rename = "ref")]
    git_ref: String,
    sha: String,
    repo: Option<RepositoryId>,
}

#[derive(Deserialize)]
struct RepositoryId {
    id: NonZeroU64,
}

#[derive(Deserialize)]
struct ObjectId {
    sha: String,
}

#[derive(Deserialize)]
struct Commit {
    sha: String,
    tree: ObjectId,
    parents: Vec<ObjectId>,
}

#[derive(Deserialize)]
struct Tree {
    sha: String,
    truncated: bool,
    tree: Vec<TreeEntry>,
}

#[derive(Deserialize)]
struct TreeEntry {
    path: String,
    mode: String,
    #[serde(rename = "type")]
    kind: String,
    sha: String,
}

#[derive(Deserialize)]
struct Blob {
    sha: String,
    size: usize,
    encoding: String,
    content: String,
}

impl GitHubApp {
    /// A signed event's SHA is only the expected head. Read current PR state
    /// under the bound installation before reading any contents, and never
    /// mint a contents token for a foreign or missing head repository.
    pub async fn read_pr_manifests(
        &self,
        target: &PrTarget,
    ) -> Result<ManifestRead, GitHubAnnotationError> {
        let repository = target.repository();
        let pull_requests = self
            .repository_session(repository, Permission::PullRequestsRead)
            .await?;
        let pr: PullRequest = pull_requests
            .get_pr_object(&format!("pulls/{}", target.number()))
            .await?;
        let selection = match pr.select(target)? {
            Ok(selection) => selection,
            Err(status) => return Ok(ManifestRead::Unavailable(status)),
        };
        let contents = self
            .repository_session(repository, Permission::ContentsRead)
            .await?;
        let candidate = contents.git_commit(selection.candidate).await?;
        if !candidate.has_parents(selection.base, selection.head)? {
            // GitHub generates the test merge asynchronously. Even an open
            // mergeable PR can return a cached test merge for an older pair.
            return Ok(ManifestRead::Unavailable(ManifestUnavailable::Stale));
        }
        let base = contents.git_commit(selection.base).await?;
        let base_tree = parse_sha(&base.tree.sha)?;
        let candidate_tree = parse_sha(&candidate.tree.sha)?;
        let base_blob = contents.root_manifest_id(base_tree).await?;
        let candidate_blob = if candidate_tree == base_tree {
            base_blob
        } else {
            contents.root_manifest_id(candidate_tree).await?
        };
        let base_manifest = contents.read_manifest(base_blob).await?;
        let candidate_manifest = if candidate_blob == base_blob {
            CandidateManifest::Same
        } else {
            CandidateManifest::Different(contents.read_manifest(candidate_blob).await?)
        };
        Ok(ManifestRead::Ready(PinnedManifests {
            selection,
            base_manifest,
            candidate_manifest,
        }))
    }
}

#[derive(PartialEq, Eq)]
struct Selection {
    target_branch: String,
    base: CommitSha,
    head: CommitSha,
    candidate: CommitSha,
}

impl PullRequest {
    fn select(
        self,
        target: &PrTarget,
    ) -> Result<Result<Selection, ManifestUnavailable>, GitHubAnnotationError> {
        let id = target.repository().repository_id();
        if self.number != target.number() || !has_repo(&self.base, id) {
            return Err(GitHubAnnotationError::InvalidResponse);
        }
        match self.state.as_str() {
            "open" => {}
            "closed" => return Ok(Err(ManifestUnavailable::Closed)),
            _ => return Err(GitHubAnnotationError::InvalidResponse),
        }
        if !has_repo(&self.head, id) {
            return Ok(Err(ManifestUnavailable::UntrustedHead));
        }
        let head = parse_sha(&self.head.sha)?;
        if head.as_str() != target.head_sha() {
            return Ok(Err(ManifestUnavailable::Stale));
        }
        let merge_sha = match (self.mergeable, self.merge_commit_sha) {
            (Some(false), _) => return Ok(Err(ManifestUnavailable::MergeConflict)),
            (Some(true), Some(sha)) => sha,
            _ => return Ok(Err(ManifestUnavailable::MergePending)),
        };
        if self.base.git_ref.is_empty()
            || self.base.git_ref.len() > 1024
            || self.base.git_ref.chars().any(char::is_control)
        {
            return Err(GitHubAnnotationError::InvalidResponse);
        }
        Ok(Ok(Selection {
            target_branch: self.base.git_ref,
            base: parse_sha(&self.base.sha)?,
            head,
            candidate: parse_sha(&merge_sha)?,
        }))
    }
}

fn has_repo(reference: &PullRef, id: u64) -> bool {
    reference
        .repo
        .as_ref()
        .is_some_and(|repo| repo.id.get() == id)
}

impl Commit {
    fn has_parents(&self, base: CommitSha, head: CommitSha) -> Result<bool, GitHubAnnotationError> {
        let [first, second] = self.parents.as_slice() else {
            return Ok(false);
        };
        Ok(parse_sha(&first.sha)? == base && parse_sha(&second.sha)? == head)
    }
}

impl AnnotationSession<'_> {
    async fn git_commit(&self, sha: CommitSha) -> Result<Commit, GitHubAnnotationError> {
        let commit: Commit = self
            .get_pr_object(&format!("git/commits/{}", sha.as_str()))
            .await?;
        check_sha(&commit.sha, sha)?;
        Ok(commit)
    }

    async fn root_manifest_id(
        &self,
        sha: CommitSha,
    ) -> Result<Option<CommitSha>, GitHubAnnotationError> {
        let tree: Tree = self
            .get_pr_object(&format!("git/trees/{}", sha.as_str()))
            .await?;
        tree.manifest(sha)
    }

    async fn read_manifest(
        &self,
        manifest: Option<CommitSha>,
    ) -> Result<Option<String>, GitHubAnnotationError> {
        let Some(manifest) = manifest else {
            return Ok(None);
        };
        let blob: Blob = self
            .get_pr_object(&format!("git/blobs/{}", manifest.as_str()))
            .await?;
        blob.decode(manifest).map(Some)
    }

    async fn get_pr_object<T: DeserializeOwned>(
        &self,
        suffix: &str,
    ) -> Result<T, GitHubAnnotationError> {
        let request = self.request(Method::GET, &format!("{}/{}", self.repo_path, suffix));
        read_bounded_json(
            read_response(request, StatusCode::OK).await?,
            MAX_RECORD_BYTES,
        )
        .await
    }
}

impl Tree {
    fn manifest(&self, sha: CommitSha) -> Result<Option<CommitSha>, GitHubAnnotationError> {
        check_sha(&self.sha, sha)?;
        if self.truncated {
            return Err(GitHubAnnotationError::InvalidResponse);
        }
        let mut matching = self.tree.iter().filter(|entry| entry.path == "forest.cue");
        let Some(entry) = matching.next() else {
            return Ok(None);
        };
        if matching.next().is_some()
            || entry.kind != "blob"
            || !matches!(entry.mode.as_str(), "100644" | "100755")
        {
            return Err(GitHubAnnotationError::InvalidResponse);
        }
        parse_sha(&entry.sha).map(Some)
    }
}

impl Blob {
    fn decode(self, sha: CommitSha) -> Result<String, GitHubAnnotationError> {
        String::from_utf8(self.decode_bytes(sha, MAX_MANIFEST_BYTES)?)
            .map_err(|_| GitHubAnnotationError::InvalidResponse)
    }

    fn decode_bytes(mut self, sha: CommitSha, limit: usize) -> Result<Vec<u8>, GitHubAnnotationError> {
        check_sha(&self.sha, sha)?;
        if self.encoding != "base64" || self.size > limit {
            return Err(GitHubAnnotationError::InvalidResponse);
        }
        self.content.retain(|ch| !matches!(ch, '\r' | '\n'));
        if self.content.len() != self.size.div_ceil(3) * 4 {
            return Err(GitHubAnnotationError::InvalidResponse);
        }
        let bytes = STANDARD
            .decode(self.content)
            .map_err(|_| GitHubAnnotationError::InvalidResponse)?;
        if bytes.len() != self.size {
            return Err(GitHubAnnotationError::InvalidResponse);
        }
        Ok(bytes)
    }
}

fn parse_sha(sha: &str) -> Result<CommitSha, GitHubAnnotationError> {
    CommitSha::parse(sha).map_err(|_| GitHubAnnotationError::InvalidResponse)
}

fn check_sha(actual: &str, expected: CommitSha) -> Result<(), GitHubAnnotationError> {
    if parse_sha(actual)? != expected {
        return Err(GitHubAnnotationError::InvalidResponse);
    }
    Ok(())
}
