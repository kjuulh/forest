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
        let contents = self
            .repository_session(pin.target.repository(), Permission::ContentsRead)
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
        let latest: PullRequest = pr_session.get_pr_object(&path).await?;
        if latest.select(pin.target)?.ok().as_ref() != Some(&current) {
            return Ok(None);
        }
        Ok(Some(HubspotPlanSource {
            pin: current,
            files,
        }))
    }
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
