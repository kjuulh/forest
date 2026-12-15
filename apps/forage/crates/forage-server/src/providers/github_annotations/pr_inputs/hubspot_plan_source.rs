//! Reads the exact HubSpot PR candidate approved by the operator. Nothing
//! returned here grants access to the state store or provider credentials.

use super::*;

// The independently reviewed HubSpot root has no child modules or tfvars.
// A new input path requires a new root policy, not silently dropping a file
// OpenTofu would have automatically loaded.
const ROOT_FILES: [&str; 7] = [
    ".terraform.lock.hcl",
    "forest.cue",
    "forest_override.tf",
    "main.tf",
    "properties.tf",
    "providers.tf",
    "variables.tf",
];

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
        if current.target_branch != "main"
            || current.base != pin.base
            || current.candidate != pin.candidate
        {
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
