use std::{
    collections::HashMap,
    fs,
    path::{Path, PathBuf},
};

use anyhow::{Context, ensure};

use super::{Snapshot, rewrite};

const CACHE: &str = ".forest-modules";

// Both paths are relative to the staged root. Local calls may traverse to a
// sibling, but never out of the selected subtree (or into our private cache).
#[derive(Default)]
struct Module {
    package: PathBuf,
    directory: PathBuf,
}

impl Module {
    fn local(&self, source: &str) -> anyhow::Result<Self> {
        let mut directory = self.directory.clone();
        for part in source.split_terminator('/') {
            match part {
                "." => {}
                ".." => ensure!(
                    directory != self.package && directory.pop(),
                    "module escapes its package"
                ),
                name => {
                    ensure!(
                        !matches!(name, "" | ".git" | ".terraform" | CACHE)
                            && name
                                .bytes()
                                .all(|b| b.is_ascii_alphanumeric() || b"-_.".contains(&b)),
                        "invalid local module path"
                    );
                    directory.push(name);
                }
            }
        }
        Ok(Self {
            package: self.package.clone(),
            directory,
        })
    }
}

enum Step {
    Enter(Module),
    Leave(PathBuf),
}

pub(super) fn stage(root: &Path, snapshots: &[Snapshot]) -> anyhow::Result<()> {
    check_source(root)?;
    let mut pending = vec![Step::Enter(Module::default())];
    let mut complete = HashMap::new();
    while let Some(step) = pending.pop() {
        let module = match step {
            Step::Leave(directory) => {
                complete.insert(directory, true);
                continue;
            }
            Step::Enter(module) => module,
        };
        if let Some(done) = complete.get(&module.directory) {
            ensure!(*done, "cyclic module call");
            continue;
        }
        complete.insert(module.directory.clone(), false);
        pending.push(Step::Leave(module.directory.clone()));
        for entry in fs::read_dir(root.join(&module.directory)).context("missing local module")? {
            let entry = entry?;
            if !entry.file_type()?.is_file() {
                continue;
            }
            let name = entry.file_name();
            let name = name.to_str().context("invalid module filename")?;
            ensure!(
                !name.ends_with(".tf.json") && !name.ends_with(".tofu.json"),
                "JSON module configurations are not supported"
            );
            if !name.ends_with(".tf") && !name.ends_with(".tofu") {
                continue;
            }
            rewrite::calls(&entry.path(), |source, version| {
                if source.starts_with("./") || source.starts_with("../") {
                    ensure!(version.is_none(), "local module may not specify a version");
                    pending.push(Step::Enter(module.local(source)?));
                    return Ok(None);
                }
                let (index, snapshot) = snapshots
                    .iter()
                    .enumerate()
                    .find(|(_, s)| s.source == source && s.version.as_deref() == version)
                    .context("unapproved module source or version")?;
                let mut package = format!("{CACHE}/{index}");
                if snapshot.subdirectory != "." {
                    package.push('/');
                    package.push_str(&snapshot.subdirectory);
                }
                let destination = root.join(&package);
                if !destination.try_exists()? {
                    snapshot.materialize(&destination)?;
                    check_source(&destination)?;
                }
                let directory = PathBuf::from(&package);
                pending.push(Step::Enter(Module {
                    package: directory.clone(),
                    directory,
                }));
                let depth = module.directory.components().count();
                let prefix = if depth == 0 {
                    "./".to_owned()
                } else {
                    "../".repeat(depth)
                };
                Ok(Some(prefix + package.as_str()))
            })?;
        }
    }
    Ok(())
}

// Check the private artifact before we introduce any generated module path.
// OpenTofu init can also load test modules, outside ordinary module blocks.
fn check_source(root: &Path) -> anyhow::Result<()> {
    ensure!(
        root.symlink_metadata()?.is_dir(),
        "expected a private source directory"
    );
    let mut directories = vec![root.to_owned()];
    while let Some(directory) = directories.pop() {
        for entry in fs::read_dir(directory)? {
            let entry = entry?;
            let kind = entry.file_type()?;
            let name = entry.file_name();
            let name = name.to_str().context("invalid deployment filename")?;
            ensure!(
                kind.is_file() || kind.is_dir(),
                "unsupported deployment file type"
            );
            ensure!(
                !matches!(name, CACHE | ".git" | ".terraform"),
                "reserved deployment path"
            );
            ensure!(
                ![
                    ".tftest.hcl",
                    ".tftest.json",
                    ".tofutest.hcl",
                    ".tofutest.json"
                ]
                .iter()
                .any(|suffix| name.ends_with(suffix)),
                "test modules are not supported"
            );
            if kind.is_dir() {
                directories.push(entry.path());
            }
        }
    }
    Ok(())
}
