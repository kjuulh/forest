use std::{
    collections::{BTreeMap, BTreeSet},
    path::Path,
};

use anyhow::{Context, Result, ensure};

mod git;
mod paths;
#[cfg(test)]
mod tests;

pub(super) fn config(path: &str) -> bool {
    [".tf", ".tf.json", ".tofu", ".tofu.json"]
        .iter()
        .any(|suffix| path.ends_with(suffix))
}

pub(super) fn is_override(path: &str) -> bool {
    let file = path.rsplit('/').next().unwrap();
    let stem = file.trim_end_matches(".json").rsplit_once('.').unwrap().0;
    stem == "override" || stem.ends_with("_override")
}

struct Entry {
    mode: u32,
    oid: String,
}

impl Entry {
    fn check_mode(&self, path: &str, included: bool) -> Result<()> {
        // file() and templatefile() need the script bytes, not its Git execute bit.
        ensure!(
            self.mode == 0o100644 || (included && path.ends_with(".sh") && self.mode == 0o100755),
            "expected a regular file; only explicitly included .sh assets may have an execute bit: {path:?}"
        );
        Ok(())
    }
}

pub(super) struct Tree(BTreeMap<String, Entry>);

impl Tree {
    pub(super) fn read(commit: &str) -> Result<Self> {
        git::tree(Path::new("."), commit)
    }

    pub(super) fn has(&self, path: &str) -> bool {
        self.0.contains_key(path)
    }

    pub(super) fn read_cue(&self) -> Result<String> {
        let entry = self
            .0
            .get(super::CUE)
            .context("no committed forest.cue; use --adoption for a reviewed restore tree")?;
        ensure!(entry.mode == 0o100644, "expected a regular forest.cue");
        git::blob(&entry.oid)
    }

    // A typo must not silently change which project is packaged on a different branch.
    fn exclusions(&self, dirs: &[String]) -> Result<BTreeSet<String>> {
        let mut prefixes = BTreeSet::new();
        for dir in dirs {
            ensure!(
                forest_manifest::native_asset::allowed_path(dir)
                    && !dir.contains(['*', '?', '[', ']', '{', '}']),
                "expected an exact root-relative exclude directory: {dir:?}"
            );
            ensure!(
                prefixes.insert(format!("{dir}/")),
                "duplicate exclude: {dir:?}"
            );
        }
        let mut previous: Option<&str> = None;
        for prefix in &prefixes {
            ensure!(
                !previous.is_some_and(|parent| prefix.starts_with(parent)),
                "overlapping exclude: {prefix:?}"
            );
            previous = Some(prefix);
            ensure!(
                self.0
                    .range::<String, _>(prefix..)
                    .take_while(|(path, _)| path.starts_with(prefix))
                    .any(|(path, _)| config(path)),
                "exclude does not contain tracked Terraform configuration: {prefix:?}"
            );
        }
        Ok(prefixes)
    }

    fn includes<'a>(&self, includes: &'a [String]) -> Result<BTreeSet<&'a str>> {
        let mut requested = BTreeSet::new();
        for path in includes {
            ensure!(
                paths::asset(path) && self.has(path),
                "unsafe, redundant or missing include: {path:?}"
            );
            ensure!(requested.insert(path.as_str()), "duplicate include");
        }
        Ok(requested)
    }

    fn selection(
        &self,
        includes: &[String],
        excludes: &[String],
        adoption: bool,
    ) -> Result<Vec<(&str, &str)>> {
        let requested = self.includes(includes)?;
        let prefixes = self.exclusions(excludes)?;
        let mut selected = Vec::new();
        let mut root = false;
        for (path, entry) in &self.0 {
            paths::check_metadata(path)?;
            let included = requested.contains(path.as_str());
            if prefixes
                .range::<String, _>(..=path)
                .next_back()
                .is_some_and(|dir| path.starts_with(dir))
            {
                ensure!(!included, "include inside excluded directory: {path:?}");
                continue;
            }
            if !included && !paths::automatic(path, adoption)? {
                continue;
            }
            entry.check_mode(path, included)?;
            root |= !path.contains('/') && config(path) && !is_override(path);
            selected.push((path.as_str(), entry.oid.as_str()));
        }
        ensure!(
            root && self.has(".terraform.lock.hcl"),
            "expected a root module and committed .terraform.lock.hcl"
        );
        Ok(selected)
    }

    pub(super) fn stage(
        &self,
        config: &super::Config,
        adoption: bool,
        write: &mut impl FnMut(&str, &[u8]) -> Result<()>,
    ) -> Result<()> {
        let files = self.selection(&config.include, &config.exclude, adoption)?;
        git::stage(files, write)
    }
}
