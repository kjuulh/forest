//! Digest of the complete attributed file set for a sealed release artifact.
//! This format is independent of upload order and archive metadata. A digest
//! does not seal a mutable upload: the storage adapter must publish immutable
//! bytes and recheck this commitment before handing those bytes to a runner.

use sha2::{Digest, Sha256};

const FORMAT: &[u8] = b"forest-release-artifact-v1\0";
pub const MAX_FILES: usize = 1024;
pub const MAX_BODY_BYTES: usize = 32 * 1024 * 1024;
const MAX_LABEL_BYTES: usize = 1024;

#[derive(Clone, Copy)]
pub enum Category {
    Deployment,
    Spec,
    Attachment,
}

pub struct File<'a> {
    pub path: &'a str,
    pub category: Category,
    pub environment: &'a str,
    pub destination: &'a str,
    pub content: &'a [u8],
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum InvalidArtifact {
    #[error("artifact has no files")]
    Empty,
    #[error("artifact exceeds the sealed release limit")]
    Limit,
    #[error("artifact contains a noncanonical path or label")]
    InvalidIdentity,
    #[error("artifact paths conflict")]
    ConflictingPath,
}

/// Hash all categories, including the spec used to select the deployment and
/// the exact final environment/destination attribution for every file. Path
/// uniqueness is global because the working directory is a single namespace.
pub fn commit<'a>(files: impl IntoIterator<Item = File<'a>>) -> Result<[u8; 32], InvalidArtifact> {
    let mut files: Vec<_> = files.into_iter().take(MAX_FILES + 1).collect();
    if files.is_empty() {
        return Err(InvalidArtifact::Empty);
    }
    if files.len() > MAX_FILES {
        return Err(InvalidArtifact::Limit);
    }
    files.sort_unstable_by_key(|file| file.path);
    if files.windows(2).any(|pair| pair[0].path == pair[1].path) {
        return Err(InvalidArtifact::ConflictingPath);
    }

    let mut remaining = MAX_BODY_BYTES;
    for file in &files {
        if file.content.len() > remaining {
            return Err(InvalidArtifact::Limit);
        }
        remaining -= file.content.len();
        if !valid_path(file.path)
            || !valid_label(file.environment)
            || !valid_label(file.destination)
        {
            return Err(InvalidArtifact::InvalidIdentity);
        }
        let mut path = file.path;
        while let Some((parent, _)) = path.rsplit_once('/') {
            if files
                .binary_search_by_key(&parent, |entry| entry.path)
                .is_ok()
            {
                return Err(InvalidArtifact::ConflictingPath);
            }
            path = parent;
        }
    }

    let mut digest = Sha256::new();
    digest.update(FORMAT);
    digest.update((files.len() as u64).to_be_bytes());
    for file in files {
        digest.update([match file.category {
            Category::Deployment => 1,
            Category::Spec => 2,
            Category::Attachment => 3,
        }]);
        for field in [
            file.path.as_bytes(),
            file.environment.as_bytes(),
            file.destination.as_bytes(),
            file.content,
        ] {
            digest.update((field.len() as u64).to_be_bytes());
            digest.update(field);
        }
    }
    Ok(digest.finalize().into())
}

fn valid_path(path: &str) -> bool {
    valid_label(path)
        && !path.contains(['\\', ':'])
        && path
            .split('/')
            .all(|segment| !matches!(segment, "" | "." | ".."))
}

fn valid_label(value: &str) -> bool {
    value.len() <= MAX_LABEL_BYTES && !value.chars().any(char::is_control)
}

#[cfg(test)]
mod tests;
