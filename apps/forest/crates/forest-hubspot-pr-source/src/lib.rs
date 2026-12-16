use std::collections::BTreeMap;

pub const INSTALLATION: u64 = 182641193;
pub const REPOSITORY: u64 = 1231994854;
pub const PR: u64 = 59;
pub const ROOT_FILES: [&str; 7] = [
    ".terraform.lock.hcl",
    "forest.cue",
    "forest_override.tf",
    "main.tf",
    "properties.tf",
    "providers.tf",
    "variables.tf",
];

#[derive(Clone, Copy, PartialEq, Eq)]
pub struct Revision {
    pub base: [u8; 20],
    pub head: [u8; 20],
    pub candidate: [u8; 20],
}

pub type Root = BTreeMap<&'static str, String>;

#[derive(Debug)]
pub struct SourceUnavailable;

/// The private controller calls the existing App source adapter, not GitHub
/// webhook data. `read` verifies candidate parents and root; `is_current`
/// re-reads current PR metadata without downloading already verified blobs.
#[async_trait::async_trait]
pub trait Source: Send + Sync {
    async fn read(&self, revision: Revision) -> Result<Option<Root>, SourceUnavailable>;
    async fn is_current(&self, revision: Revision) -> Result<bool, SourceUnavailable>;
}
