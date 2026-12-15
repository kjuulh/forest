use std::{
    fs::{self, File},
    path::Path,
    process::{Command, Stdio},
};

use anyhow::{Context, ensure};

use super::Snapshot;

// Read Git plumbing only: no checkout, filters, submodules, lazy fetch or
// resolution of a tag against mutable refs. Never search parent repositories.
fn git(repository: &Path) -> Command {
    let mut command = super::super::worker_command("git");
    command
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_ALLOW_PROTOCOL", "")
        .env("GIT_NO_LAZY_FETCH", "1")
        .env("GIT_NO_REPLACE_OBJECTS", "1")
        .current_dir(repository)
        .arg("--git-dir=.")
        .stdin(Stdio::null())
        .stderr(Stdio::null());
    command
}

#[cfg(all(test, target_os = "linux"))]
#[test]
fn git_plumbing_cannot_inherit_a_worker_descriptor() {
    use std::os::fd::AsRawFd;

    let sentinel = super::super::sentinel();
    let dir = tempfile::tempdir().unwrap();
    let alias = format!(
        "alias.probe=!test ! -e /proc/self/fd/{}",
        sentinel.as_raw_fd()
    );
    assert!(
        git(dir.path())
            .args(["-c", &alias, "probe"])
            .status()
            .unwrap()
            .success()
    );
}

pub(super) fn check_repository(repository: &Path) -> anyhow::Result<()> {
    let objects = repository.join("objects");
    ensure!(
        objects.canonicalize().context("missing module objects")? == objects
            && !objects.join("info/alternates").try_exists()?,
        "module objects must be self-contained"
    );
    let bare = git(repository)
        .args(["rev-parse", "--is-bare-repository"])
        .output()?;
    ensure!(
        bare.status.success() && bare.stdout == b"true\n",
        "expected a bare module repository"
    );
    Ok(())
}

fn full_sha(oid: &str) -> bool {
    oid.len() == 40 && oid.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

pub(super) fn check_commit(repository: &Path, commit: &str) -> anyhow::Result<()> {
    ensure!(full_sha(commit), "expected a full module commit SHA-1");
    let object = git(repository).args(["cat-file", "-t", commit]).output()?;
    ensure!(
        object.status.success() && object.stdout == b"commit\n",
        "missing or invalid module commit"
    );
    Ok(())
}

impl Snapshot {
    pub(super) fn materialize(&self, destination: &Path) -> anyhow::Result<()> {
        let subdirectory = if self.subdirectory == "." {
            ""
        } else {
            &self.subdirectory
        };
        let tree = format!("{}:{subdirectory}", self.commit);
        let listing = git(&self.repository)
            .args(["ls-tree", "-rz", &tree])
            .output()?;
        ensure!(
            listing.status.success() && !listing.stdout.is_empty(),
            "missing or empty pinned module tree"
        );
        // -z leaves paths unquoted. Never allow a tree entry to navigate or
        // create a symlink, Git working copy, or nested module cache.
        for entry in std::str::from_utf8(&listing.stdout)?.split_terminator('\0') {
            let (header, path) = entry
                .split_once('\t')
                .context("invalid module tree record")?;
            let (mode, oid) = header
                .split_once(" blob ")
                .context("expected a regular module file")?;
            ensure!(
                matches!(mode, "100644" | "100755")
                    && full_sha(oid)
                    && path
                        .split('/')
                        .all(|c| !matches!(c, "" | "." | ".." | ".git" | ".terraform")),
                "invalid module file path or type"
            );
            let file = destination.join(path);
            fs::create_dir_all(file.parent().context("invalid module file path")?)?;
            let output = File::create_new(&file)?;
            let status = git(&self.repository)
                .args(["cat-file", "blob", oid])
                .stdout(output)
                .status()?;
            ensure!(status.success(), "cannot materialize pinned module blob");
            #[cfg(unix)]
            if mode == "100755" {
                use std::os::unix::fs::PermissionsExt;
                fs::set_permissions(file, fs::Permissions::from_mode(0o700))?;
            }
        }
        Ok(())
    }
}
