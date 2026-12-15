use std::{
    collections::BTreeMap,
    io::{BufRead, BufReader, Write},
    path::Path,
    process::{Command, Stdio},
};

use anyhow::{Context, Result, bail, ensure};
use forest_manifest::native_asset::MAX_ZIP_BYTES;

use super::{Entry, Tree};

#[cfg(test)]
mod tests;

fn git() -> Command {
    let mut cmd = Command::new("git");
    cmd.arg("--no-replace-objects")
        .env("GIT_NO_LAZY_FETCH", "1");
    cmd
}

fn output(repo: &Path, args: &[&str]) -> Result<String> {
    let result = git().current_dir(repo).args(args).output()?;
    ensure!(
        result.status.success(),
        "git {} failed; use a locally available commit",
        args[0]
    );
    String::from_utf8(result.stdout).context("expected UTF-8 Git paths and source")
}

fn verify_commit(repo: &Path, commit: &str) -> Result<()> {
    let format = output(repo, &["rev-parse", "--show-object-format=storage"])?;
    let digits = match format.trim_end() {
        "sha1" => 40,
        "sha256" => 64,
        other => bail!("unsupported Git object format: {other}"),
    };
    ensure!(
        commit.len() == digits
            && commit
                .bytes()
                .all(|c| matches!(c, b'0'..=b'9' | b'a'..=b'f')),
        "--native requires a full lowercase commit SHA ({digits} hex digits)"
    );
    // Peeling also accepts annotated tags. Only the exact ID recorded in the manifest may pass.
    let oid = output(
        repo,
        &["rev-parse", "--verify", &format!("{commit}^{{commit}}")],
    )?;
    ensure!(
        oid.trim_end() == commit,
        "expected a commit, not a tag or ref"
    );
    Ok(())
}

pub(super) fn tree(repo: &Path, commit: &str) -> Result<Tree> {
    verify_commit(repo, commit)?;
    let tree = output(repo, &["ls-tree", "--full-tree", "-r", "-z", commit])?;
    let mut entries = BTreeMap::new();
    for row in tree.split_terminator('\0') {
        let (meta, path) = row.split_once('\t').context("invalid ls-tree row")?;
        let (mode, rest) = meta.split_once(' ').context("missing Git file mode")?;
        let (_, oid) = rest.split_once(' ').context("missing Git object ID")?;
        let mode = u32::from_str_radix(mode, 8)?;
        ensure!(
            !matches!(mode, 0o160000 | 0o120000),
            "links and submodules are not supported: {path:?}"
        );
        let entry = Entry {
            mode,
            oid: oid.into(),
        };
        ensure!(
            entries.insert(path.into(), entry).is_none(),
            "duplicate Git path"
        );
    }
    Ok(Tree(entries))
}

pub(super) fn blob(oid: &str) -> Result<String> {
    output(Path::new("."), &["cat-file", "blob", oid])
}

pub(super) fn stage(
    files: Vec<(&str, &str)>,
    write: &mut impl FnMut(&str, &[u8]) -> Result<()>,
) -> Result<()> {
    // Request only selected objects. Never materialize excluded state, tfvars or caches.
    let mut child = git()
        .args(["cat-file", "--batch"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()?;
    let result = copy_blobs(
        child.stdin.take().unwrap(),
        BufReader::new(child.stdout.take().unwrap()),
        files,
        write,
    );
    let status = child.wait()?;
    result?;
    ensure!(status.success(), "git cat-file failed");
    Ok(())
}

fn copy_blobs(
    mut input: impl Write,
    mut output: impl BufRead,
    files: Vec<(&str, &str)>,
    write: &mut impl FnMut(&str, &[u8]) -> Result<()>,
) -> Result<()> {
    let mut header = String::new();
    let mut buf = Vec::new();
    for (path, oid) in files {
        writeln!(input, "{oid}")?;
        header.clear();
        output.read_line(&mut header)?;
        let size: usize = header
            .trim_end()
            .strip_prefix(oid)
            .and_then(|s| s.strip_prefix(" blob "))
            .context("missing source blob")?
            .parse()?;
        if path.ends_with(".zip") {
            ensure!(
                (1..=MAX_ZIP_BYTES).contains(&size),
                "expected a nonempty ZIP of at most 64 KiB: {path}"
            );
        }
        buf.resize(size.checked_add(1).context("oversized Git blob")?, 0);
        output.read_exact(&mut buf)?;
        ensure!(buf[size] == b'\n', "truncated Git blob");
        write(path, &buf[..size])?;
    }
    Ok(())
}
