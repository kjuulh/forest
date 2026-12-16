use std::path::{Path, PathBuf};

use anyhow::{Context, ensure};
use semver::Version;
use serde::Deserialize;
use sha2::{Digest, Sha256};
use uuid::Uuid;

mod catalog;
#[cfg(test)]
mod fixture;
mod installer;
mod rewrite;
#[cfg(test)]
mod tests;

pub const MODULE_MIRROR_KEY: &str = "forest_git_module_mirrors";
pub const MODULE_CATALOG: &str = "/usr/local/share/forest/git-modules";
pub const NORMAL_MODULE_CATALOG: &str = "/usr/local/share/forest/terraform-modules";
pub const NORMAL_MODULE_MIRROR_KEY: &str = "terraform_module_mirror";

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Binding {
    project_id: Uuid,
    environment: String,
    repository: String,
    pins: Vec<Pin>,
}

#[derive(Deserialize)]
#[serde(untagged, deny_unknown_fields)]
enum Pin {
    Git {
        tag: String,
        subdirectory: String,
        commit: String,
    },
    Registry {
        source: String,
        version: String,
        subdirectory: String,
        commit: String,
    },
}

#[derive(Debug)]
struct Snapshot {
    source: String,
    version: Option<String>,
    repository: PathBuf,
    subdirectory: String,
    commit: String,
}

#[derive(Debug)]
pub struct ModuleMirror {
    snapshots: Vec<Snapshot>,
    identity: String,
}

fn valid_name(name: &str) -> bool {
    name.as_bytes()
        .first()
        .is_some_and(u8::is_ascii_alphanumeric)
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"-_.".contains(&b))
        && !name.contains("..")
        && !name.ends_with('.')
}

fn matching_bindings(
    raw: &str,
    project_id: Uuid,
    environment: &str,
) -> anyhow::Result<Vec<Binding>> {
    let bindings: Vec<Binding> =
        serde_json::from_str(raw).map_err(|_| anyhow::anyhow!("invalid module mirror bindings"))?;
    let mut matches: Vec<_> = bindings
        .into_iter()
        .filter(|b| b.project_id == project_id && b.environment == environment)
        .collect();
    matches.sort_unstable_by(|a, b| a.repository.cmp(&b.repository));
    ensure!(
        matches
            .windows(2)
            .all(|pair| pair[0].repository != pair[1].repository),
        "duplicate {MODULE_MIRROR_KEY} repository"
    );
    Ok(matches)
}

/// Stage from the operator's destination-specific bundle, never from a
/// repository path or pins supplied by the release or destination metadata.
pub fn stage_normal_modules(
    catalog: &Path,
    root: &Path,
    destination_id: Uuid,
    project_id: Uuid,
    environment: &str,
) -> anyhow::Result<String> {
    let bundle = catalog.join(destination_id.to_string());
    let raw = std::fs::read_to_string(bundle.join("bindings.json"))
        .context("read the operator's Terraform module mirror bindings")?;
    let bindings = matching_bindings(&raw, project_id, environment)?;
    ensure!(
        !bindings.is_empty(),
        "no Terraform module mirror binding for this project and environment"
    );
    let mirror = ModuleMirror::prepare(&bundle, bindings)?;
    mirror.stage(root)?;
    Ok(mirror.identity)
}

impl ModuleMirror {
    /// The catalog is operator-owned and immutable through staging. No catalog
    /// path, Git configuration, object store or credentials go to OpenTofu.
    pub async fn select(
        catalog: &Path,
        bindings: Option<&str>,
        project_id: Uuid,
        environment: &str,
    ) -> anyhow::Result<Option<Self>> {
        let Some(raw) = bindings else { return Ok(None) };
        let matches = matching_bindings(raw, project_id, environment)
            .with_context(|| format!("select {MODULE_MIRROR_KEY} binding"))?;
        if matches.is_empty() {
            return Ok(None);
        }
        let root = catalog.to_owned();
        tokio::task::spawn_blocking(move || Self::prepare(&root, matches))
            .await?
            .map(Some)
    }

    fn prepare(catalog: &Path, bindings: Vec<Binding>) -> anyhow::Result<Self> {
        let catalog = catalog.canonicalize()?;
        let mut snapshots = Vec::new();
        let mut digest = Sha256::new();
        for binding in bindings {
            let name = binding.repository;
            ensure!(
                name.split_once('/')
                    .is_some_and(|(owner, repo)| valid_name(owner) && valid_name(repo)),
                "expected a GitHub owner/repository in {MODULE_MIRROR_KEY}"
            );
            ensure!(!binding.pins.is_empty(), "missing module pins");
            let repository = catalog.join(format!("{name}.git"));
            catalog::check_repository(&repository)?;
            for pin in binding.pins {
                let (source, version, subdirectory, commit) = match pin {
                    Pin::Git {
                        tag,
                        subdirectory,
                        commit,
                    } => {
                        ensure!(
                            tag.split('/')
                                .all(|s| valid_name(s) && !s.ends_with(".lock")),
                            "invalid module tag"
                        );
                        let source =
                            format!("git::https://github.com/{name}.git//{subdirectory}?ref={tag}");
                        (source, None, subdirectory, commit)
                    }
                    Pin::Registry {
                        source,
                        version,
                        subdirectory,
                        commit,
                    } => {
                        ensure!(
                            source.split('/').count() == 3
                                && source.split('/').all(valid_name)
                                && Version::parse(&version).is_ok(),
                            "expected a registry module and exact version"
                        );
                        (source, Some(version), subdirectory, commit)
                    }
                };
                ensure!(
                    (version.is_some() && subdirectory == ".")
                        || subdirectory.split('/').all(valid_name),
                    "invalid module subdirectory"
                );
                catalog::check_commit(&repository, &commit)?;
                snapshots.push(Snapshot {
                    source,
                    version,
                    repository: repository.clone(),
                    subdirectory,
                    commit,
                });
            }
        }
        snapshots.sort_unstable_by(|a, b| (&a.source, &a.version).cmp(&(&b.source, &b.version)));
        ensure!(
            snapshots
                .windows(2)
                .all(|pair| pair[0].source != pair[1].source || pair[0].version != pair[1].version),
            "duplicate module source pin"
        );
        for pin in &snapshots {
            digest.update(
                pin.repository
                    .strip_prefix(&catalog)?
                    .as_os_str()
                    .as_encoded_bytes(),
            );
            digest.update([0]);
            for value in [
                pin.source.as_str(),
                pin.version.as_deref().unwrap_or(""),
                &pin.subdirectory,
                &pin.commit,
            ] {
                digest.update(value);
                digest.update([0]);
            }
        }
        Ok(Self {
            snapshots,
            identity: format!("sha256:{:x}", digest.finalize()),
        })
    }

    pub fn identity(&self) -> &str {
        &self.identity
    }

    pub fn stage(&self, root: &Path) -> anyhow::Result<()> {
        installer::stage(root, &self.snapshots)
    }
}

/// The caller owns an approved, private, disposable source tree and must
/// discard it on failure. Even a root without a mirror must be local-only.
pub(super) fn stage_modules(root: &Path, mirror: Option<&ModuleMirror>) -> anyhow::Result<()> {
    match mirror {
        Some(mirror) => mirror.stage(root),
        None => installer::stage(root, &[]),
    }
}
