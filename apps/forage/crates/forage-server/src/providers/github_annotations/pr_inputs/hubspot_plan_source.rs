//! Reads the exact HubSpot PR candidate approved by the operator. Nothing
//! returned here grants access to the state store or provider credentials.

use forest_hubspot_pr_source::{
    INSTALLATION, PR, REPOSITORY, ROOT_FILES, Revision, Root, Source, SourceUnavailable,
};

use super::*;

pub struct HubspotSourcePin<'a> {
    /// A target from the configured repository binding, with the approved head.
    pub target: &'a PrTarget,
    pub base: CommitSha,
    pub candidate: CommitSha,
}

/// Private execution inputs, not safe to log or publish. Stores only the
/// approved root, never an arbitrary archive or Git checkout.
pub struct HubspotPlanSource {
    pin: Selection,
    files: BTreeMap<&'static str, String>,
    title: Option<String>,
}

/// Current open PR identity without downloading any source blobs.
pub struct HubspotRevision {
    pin: Selection,
    title: Option<String>,
}

impl HubspotRevision {
    pub fn base(&self) -> CommitSha {
        self.pin.base
    }

    pub fn head(&self) -> CommitSha {
        self.pin.head
    }

    pub fn candidate(&self) -> CommitSha {
        self.pin.candidate
    }

    pub fn target_branch(&self) -> &str {
        &self.pin.target_branch
    }

    pub fn title(&self) -> Option<&str> {
        self.title.as_deref()
    }
}

impl HubspotPlanSource {
    pub fn base(&self) -> CommitSha {
        self.pin.base
    }

    pub fn head(&self) -> CommitSha {
        self.pin.head
    }

    pub fn candidate(&self) -> CommitSha {
        self.pin.candidate
    }

    pub fn target_branch(&self) -> &str {
        &self.pin.target_branch
    }

    pub fn title(&self) -> Option<&str> {
        self.title.as_deref()
    }

    pub fn into_files(self) -> BTreeMap<&'static str, String> {
        self.files
    }
}

impl GitHubApp {
    /// Return `None` if the exact approved revisions no longer describe the
    /// current open PR. Mint no contents token until the current PR matches.
    pub async fn read_hubspot_plan_source(
        &self,
        pin: HubspotSourcePin<'_>,
    ) -> Result<Option<HubspotPlanSource>, GitHubAnnotationError> {
        // Existing pinned-revision callers keep their exact behaviour.
        let pr_session = self
            .repository_session(pin.target.repository(), Permission::PullRequestsRead)
            .await?;
        let path = format!("pulls/{}", pin.target.number());
        let current: PullRequest = pr_session.get_pr_object(&path).await?;
        let Ok(current) = current.select(pin.target)? else {
            return Ok(None);
        };
        if !matches_pin(&current, &pin) {
            return Ok(None);
        }
        let Some(files) = self
            .read_hubspot_root(pin.target, &current, &pr_session)
            .await?
        else {
            return Ok(None);
        };
        Ok(Some(HubspotPlanSource {
            pin: current,
            files,
            title: None,
        }))
    }

    async fn read_hubspot_root(
        &self,
        target: &PrTarget,
        current: &Selection,
        pr_session: &AnnotationSession<'_>,
    ) -> Result<Option<BTreeMap<&'static str, String>>, GitHubAnnotationError> {
        let contents = self
            .repository_session(target.repository(), Permission::ContentsRead)
            .await?;
        let candidate = contents.git_commit(current.candidate).await?;
        if !candidate.has_parents(current.base, current.head)? {
            return Ok(None);
        }
        let root = parse_sha(&candidate.tree.sha)?;
        let tree: Tree = contents
            .get_pr_object(&format!("git/trees/{}", root.as_str()))
            .await?;
        let ids = source_ids(&tree, root)?;
        let mut files = BTreeMap::new();
        for (path, id) in ids {
            let blob: Blob = contents
                .get_pr_object(&format!("git/blobs/{}", id.as_str()))
                .await?;
            files.insert(path, blob.decode(id)?);
        }
        let latest: PullRequest = pr_session
            .get_pr_object(&format!("pulls/{}", target.number()))
            .await?;
        if latest.select(target)?.ok().as_ref() != Some(current) {
            return Ok(None);
        }
        Ok(Some(files))
    }

    pub(crate) async fn hubspot_merge(
        &self,
        repository: &RepositoryTarget,
        number: u64,
    ) -> Result<Option<(CommitSha, CommitSha)>, GitHubAnnotationError> {
        if number != PR || *repository != hubspot_repository()? {
            return Ok(None);
        }
        let session = self
            .repository_session(repository, Permission::PullRequestsRead)
            .await?;
        let pr: PullRequest = session.get_pr_object(&format!("pulls/{PR}")).await?;
        merged_revision(&pr)
    }

    /// Read the current open PR's base, head and test-merge candidate without
    /// downloading any candidate blobs.
    pub async fn current_hubspot_revision(
        &self,
    ) -> Result<Option<HubspotRevision>, GitHubAnnotationError> {
        let repository = hubspot_repository()?;
        let pr_session = self
            .repository_session(&repository, Permission::PullRequestsRead)
            .await?;
        let first: PullRequest = pr_session.get_pr_object(&format!("pulls/{PR}")).await?;
        let title = first.title.clone();
        let head = parse_sha(&first.head.sha)?;
        let target = PrTarget::new(repository, PR, head.as_str().to_string(), 1)
            .map_err(|_| GitHubAnnotationError::InvalidResponse)?;
        let current = match first.select(&target)? {
            Ok(selection) => selection,
            Err(_) => return Ok(None),
        };
        Ok(Some(HubspotRevision {
            pin: current,
            title,
        }))
    }

    /// Read the current open PR's exact test-merge candidate and seven-file
    /// root for the ordinary PR preview annotation. A signed webhook is only
    /// a wake-up; the head, base and candidate come from this GitHub read.
    pub async fn read_current_hubspot_source(
        &self,
    ) -> Result<Option<HubspotPlanSource>, GitHubAnnotationError> {
        let repository = hubspot_repository()?;
        let pr_session = self
            .repository_session(&repository, Permission::PullRequestsRead)
            .await?;
        let path = format!("pulls/{PR}");
        let first: PullRequest = pr_session.get_pr_object(&path).await?;
        let title = first.title.clone();
        let head = parse_sha(&first.head.sha)?;
        let target = PrTarget::new(repository, PR, head.as_str().to_string(), 1)
            .map_err(|_| GitHubAnnotationError::InvalidResponse)?;
        let current = match first.select(&target)? {
            Ok(selection) => selection,
            Err(_) => return Ok(None),
        };
        let Some(files) = self
            .read_hubspot_root(&target, &current, &pr_session)
            .await?
        else {
            return Ok(None);
        };
        Ok(Some(HubspotPlanSource {
            pin: current,
            files,
            title,
        }))
    }
}

// GitHub also supplies merge_commit_sha for open and closed-unmerged PRs.
fn merged_revision(
    pr: &PullRequest,
) -> Result<Option<(CommitSha, CommitSha)>, GitHubAnnotationError> {
    if pr.number != PR
        || pr.state != "closed"
        || pr.merged != Some(true)
        || pr.base.git_ref != "main"
        || !has_repo(&pr.base, REPOSITORY)
        || !has_repo(&pr.head, REPOSITORY)
    {
        return Ok(None);
    }
    let merge = pr
        .merge_commit_sha
        .as_deref()
        .ok_or(GitHubAnnotationError::InvalidResponse)?;
    Ok(Some((parse_sha(&pr.head.sha)?, parse_sha(merge)?)))
}

#[test]
fn only_a_confirmed_same_repository_main_merge_replaces_the_preview() {
    let head = "a".repeat(40);
    let merge = "b".repeat(40);
    let mut pr: PullRequest = serde_json::from_value(serde_json::json!({
        "number": PR, "state": "closed", "merged": true, "merge_commit_sha": merge,
        "head": {"sha": head, "ref": "feature", "repo": {"id": REPOSITORY}},
        "base": {"sha": "c".repeat(40), "ref": "main", "repo": {"id": REPOSITORY}}
    }))
    .unwrap();
    let (observed_head, observed_merge) = merged_revision(&pr).unwrap().unwrap();
    assert_eq!(observed_head.as_str(), head);
    assert_eq!(observed_merge.as_str(), merge);
    pr.merged = Some(false);
    assert!(merged_revision(&pr).unwrap().is_none());
    pr.merged = Some(true);
    pr.base.git_ref = "other".into();
    assert!(merged_revision(&pr).unwrap().is_none());
    pr.base.git_ref = "main".into();
    pr.head.repo = None;
    assert!(merged_revision(&pr).unwrap().is_none());
}

fn hubspot_repository() -> Result<RepositoryTarget, GitHubAnnotationError> {
    RepositoryTarget::new(
        INSTALLATION,
        REPOSITORY,
        "understory-io".into(),
        "infrastructure-hubspot".into(),
    )
    .map_err(|_| GitHubAnnotationError::InvalidResponse)
}

#[async_trait::async_trait]
impl Source for GitHubApp {
    async fn read(&self, revision: Revision) -> Result<Option<Root>, SourceUnavailable> {
        let target = pilot_target(revision)?;
        self.read_hubspot_plan_source(pilot_pin(&target, revision)?)
            .await
            .map(|source| source.map(HubspotPlanSource::into_files))
            .map_err(|_| SourceUnavailable)
    }

    async fn is_current(&self, revision: Revision) -> Result<bool, SourceUnavailable> {
        let target = pilot_target(revision)?;
        let pin = pilot_pin(&target, revision)?;
        let session = self
            .repository_session(target.repository(), Permission::PullRequestsRead)
            .await
            .map_err(|_| SourceUnavailable)?;
        let pr: PullRequest = session
            .get_pr_object(&format!("pulls/{PR}"))
            .await
            .map_err(|_| SourceUnavailable)?;
        Ok(pr
            .select(&target)
            .map_err(|_| SourceUnavailable)?
            .is_ok_and(|selection| matches_pin(&selection, &pin)))
    }
}

fn matches_pin(selection: &Selection, pin: &HubspotSourcePin<'_>) -> bool {
    selection.target_branch == "main"
        && selection.base == pin.base
        && selection.candidate == pin.candidate
}

fn pilot_target(revision: Revision) -> Result<PrTarget, SourceUnavailable> {
    let repository = RepositoryTarget::new(
        INSTALLATION,
        REPOSITORY,
        "understory-io".into(),
        "infrastructure-hubspot".into(),
    )
    .map_err(|_| SourceUnavailable)?;
    PrTarget::new(repository, PR, sha_text(revision.head), 1).map_err(|_| SourceUnavailable)
}

fn pilot_pin(
    target: &PrTarget,
    revision: Revision,
) -> Result<HubspotSourcePin<'_>, SourceUnavailable> {
    Ok(HubspotSourcePin {
        target,
        base: parse_sha(&sha_text(revision.base)).map_err(|_| SourceUnavailable)?,
        candidate: parse_sha(&sha_text(revision.candidate)).map_err(|_| SourceUnavailable)?,
    })
}

fn sha_text(bytes: [u8; 20]) -> String {
    use std::fmt::Write;
    let mut hex = String::with_capacity(40);
    for byte in bytes {
        write!(hex, "{byte:02x}").expect("writing to String is infallible");
    }
    hex
}

fn source_ids(
    tree: &Tree,
    expected: CommitSha,
) -> Result<BTreeMap<&'static str, CommitSha>, GitHubAnnotationError> {
    check_sha(&tree.sha, expected)?;
    if tree.truncated {
        return Err(GitHubAnnotationError::InvalidResponse);
    }
    let mut ids = BTreeMap::new();
    for entry in &tree.tree {
        if let Some(path) = ROOT_FILES.into_iter().find(|path| *path == entry.path) {
            if entry.kind != "blob"
                || entry.mode != "100644"
                || ids.insert(path, parse_sha(&entry.sha)?).is_some()
            {
                return Err(GitHubAnnotationError::InvalidResponse);
            }
        } else if [
            ".tf",
            ".tf.json",
            ".tofu",
            ".tofu.json",
            ".tfvars",
            ".tfvars.json",
            ".tofuvars",
            ".tofuvars.json",
        ]
        .iter()
        .any(|suffix| entry.path.ends_with(suffix))
        {
            return Err(GitHubAnnotationError::InvalidResponse);
        }
    }
    if ids.len() != ROOT_FILES.len() {
        return Err(GitHubAnnotationError::InvalidResponse);
    }
    Ok(ids)
}
