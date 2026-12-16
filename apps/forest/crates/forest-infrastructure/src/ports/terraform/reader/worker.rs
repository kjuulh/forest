use std::{
    fs,
    io::Write,
    ops::Range,
    path::{Path, PathBuf},
    process::Stdio,
};

use anyhow::{Context, ensure};
use hcl::edit::{Span, parser::parse_body};
use sha2::{Digest, Sha256};
use tokio::{
    io::{AsyncRead, AsyncReadExt},
    process::Command,
};

use super::super::worker_command;
use super::{Approval, CATALOG};

pub(super) const PROVIDERS: &str = "/usr/local/share/forest/providers";
const LOCAL_BACKEND: &str = r#"backend "local" { path = "../terraform.tfstate" }"#;

#[cfg(target_os = "linux")]
fn immutable(path: &Path) -> anyhow::Result<fs::Metadata> {
    use rustix::fs::{Access, AtFlags, CWD, accessat};
    use rustix::io::Errno;
    use std::os::unix::fs::MetadataExt;

    let meta = fs::symlink_metadata(path)?;
    // An owner can chmod a read-only file. Check effective access as well
    // to account for group membership and ACLs on ordinary worker images.
    ensure!(
        (meta.is_file() || meta.is_dir())
            && meta.uid() != rustix::process::geteuid().as_raw()
            && matches!(
                accessat(CWD, path, Access::WRITE_OK, AtFlags::EACCESS),
                Err(Errno::ACCESS | Errno::ROFS)
            ),
        "preview worker requires immutable operator paths"
    );
    Ok(meta)
}

#[cfg(target_os = "linux")]
fn operator_path(path: &Path, directory: bool) -> anyhow::Result<()> {
    for parent in path.ancestors().skip(1) {
        immutable(parent)?;
    }
    ensure!(
        immutable(path)?.is_dir() == directory,
        "invalid operator path"
    );
    Ok(())
}

#[cfg(target_os = "linux")]
pub(super) fn operator_file(path: &Path) -> anyhow::Result<Vec<u8>> {
    operator_path(path, false)?;
    Ok(fs::read(path)?)
}

#[cfg(not(target_os = "linux"))]
pub(super) fn operator_file(_: &Path) -> anyhow::Result<Vec<u8>> {
    anyhow::bail!("native previews require a Linux worker")
}

#[cfg(target_os = "linux")]
pub(super) fn check_worker() -> anyhow::Result<()> {
    // OpenTofu::select itself invokes `version`. Verify the catalog before
    // selection. Unpacked providers stay executable even on a noexec tmpfs,
    // and OpenTofu must verify their contents against h1, not a zip digest.
    for root in [CATALOG, PROVIDERS] {
        operator_path(Path::new(root), true)?;
        let mut pending = vec![PathBuf::from(root)];
        while let Some(dir) = pending.pop() {
            for entry in fs::read_dir(dir)? {
                let path = entry?.path();
                if immutable(&path)?.is_dir() {
                    pending.push(path);
                } else {
                    ensure!(
                        root != PROVIDERS || path.extension().is_none_or(|ext| ext != "zip"),
                        "preview requires an unpacked provider mirror"
                    );
                }
            }
        }
    }
    Ok(())
}

#[cfg(not(target_os = "linux"))]
pub(super) fn check_worker() -> anyhow::Result<()> {
    anyhow::bail!("native previews require a Linux worker")
}

pub(super) struct Workspace {
    #[cfg(target_os = "linux")]
    group: Group,
    dir: PathBuf,
}

// The anchor reserves the process group ID. The guardian deliberately stays
// outside it so it can kill the entire group and confirm no live members
// remain before unlinking. Only the worker holds the guardian's input pipe open;
// closing it on normal teardown or SIGKILL requests exactly the same cleanup.
// This covers trusted programs that don't detach or change UID, not arbitrary
// programs. If the group cannot be proven gone, leave the files quarantined.
#[cfg(target_os = "linux")]
struct Group {
    anchor: std::process::Child,
    guardian: std::process::Child,
}

#[cfg(target_os = "linux")]
impl Group {
    fn start(dir: &Path) -> anyhow::Result<Self> {
        use std::os::unix::process::CommandExt;

        let mut anchor = worker_command("/bin/sh")
            .process_group(0)
            .current_dir("/")
            .args(["-c", "read -r done"])
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()?;
        // The guardian holds the anchor open until it has signalled the group.
        let guard = anchor.stdin.take().expect("piped preview anchor");
        let guardian = worker_command("/bin/sh")
            .process_group(0)
            .current_dir("/")
            .env("LC_ALL", "C")
            .args([
                "-c",
                r#"
# A comm can contain spaces, closing parentheses, and newlines. Keep all
# lines and split the numeric fields only after the final closing parenthesis.
read_stat() {
    IFS= read -r stat || return 1
    while IFS= read -r line; do
        stat="$stat
$line"
    done
}
# Called only after SIGKILL, with no more phases starting. A PID namespace's
# init need not reap promptly. A zombie leader is harmless only if it has no
# other threads; kill -0 alone cannot distinguish any of these cases.
only_zombies() {
    # Never infer membership from procfs for a different PID namespace.
    read_stat < /proc/self/stat || return 2
    case "$stat" in "$$ ("*") "*) ;; *) return 2 ;; esac
    target=$1
    count=0
    seen=
    for process in /proc/[0-9]*; do
        count=$((count + 1))
        [ "$count" -le 16384 ] || return 2
        if ! read_stat 2>/dev/null < "$process/stat"; then
            [ ! -d "$process" ] || return 2
            continue
        fi
        case "$stat" in
            "${process##*/} ("*") "*) ;;
            *) return 2 ;;
        esac
        set -f
        set -- ${stat##*) }
        set +f
        [ "$#" -ge 50 ] || return 2
        case "$3" in ''|*[!0-9]*) return 2 ;; esac
        [ "$3" = "$target" ] || continue
        seen=yes
        [ "$1" = Z ] && [ "${18}" = 1 ] || return 1
    done
    # If proc showed no members while kill -0 did, require another check.
    [ "$seen" = yes ]
}
read -r done || :
kill -KILL "-$2" || exit 1
attempt=0
while :; do
    if diagnostic=$(kill -0 "-$2" 2>&1); then
        scan=0
        only_zombies "$2" || scan=$?
        case "$scan" in 0) break ;; 1) ;; *) exit 1 ;; esac
        [ "$attempt" -lt 50 ] || exit 1
        attempt=$((attempt + 1))
        /bin/sleep 0.02 || exit 1
    else
        case "$diagnostic" in
            *'No such process'|*'no such process') break ;;
            *) exit 1 ;;
        esac
    fi
done
exec /bin/rm -rf -- "$1"
"#,
                "preview-cleanup",
            ])
            .arg(dir)
            .arg(anchor.id().to_string())
            .stdin(Stdio::piped())
            .stdout(Stdio::from(guard))
            .stderr(Stdio::null())
            .spawn();
        match guardian {
            Ok(guardian) => Ok(Self { anchor, guardian }),
            Err(error) => {
                let _ = anchor.wait();
                Err(error.into())
            }
        }
    }

    fn attach(&self, command: &mut Command, file_limit: Option<u64>) {
        use std::os::unix::process::CommandExt;

        command.as_std_mut().process_group(self.anchor.id() as i32);
        let owner = std::process::id();
        // SAFETY: only syscalls and errno access between fork and exec.
        unsafe {
            command.pre_exec(move || {
                libc::umask(0o077);
                let limit = libc::rlimit {
                    rlim_cur: 0,
                    rlim_max: 0,
                };
                if libc::setrlimit(libc::RLIMIT_CORE, &limit) == -1
                    || libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGKILL, 0, 0, 0) == -1
                {
                    return Err(std::io::Error::last_os_error());
                }
                if let Some(size) = file_limit {
                    let mut limit = libc::rlimit {
                        rlim_cur: 0,
                        rlim_max: 0,
                    };
                    if libc::getrlimit(libc::RLIMIT_FSIZE, &mut limit) == -1 {
                        return Err(std::io::Error::last_os_error());
                    }
                    limit.rlim_cur = limit.rlim_cur.min(size as _);
                    limit.rlim_max = limit.rlim_max.min(size as _);
                    if libc::setrlimit(libc::RLIMIT_FSIZE, &limit) == -1 {
                        return Err(std::io::Error::last_os_error());
                    }
                }
                if libc::getppid() as u32 != owner {
                    return Err(std::io::Error::from_raw_os_error(libc::ESRCH));
                }
                Ok(())
            });
        }
    }

    fn finish(&mut self) -> anyhow::Result<()> {
        use std::os::unix::process::ExitStatusExt;

        drop(self.guardian.stdin.take());
        // The guardian confirms quiescence before removal, independently of
        // when this worker or an orphan-reaper collects exited children.
        let anchor = self.anchor.wait();
        let guardian = self.guardian.wait();
        ensure!(
            anchor?.signal() == Some(libc::SIGKILL) && guardian?.success(),
            "preview group teardown failed"
        );
        Ok(())
    }
}

#[cfg(target_os = "linux")]
impl Drop for Group {
    fn drop(&mut self) {
        if self.guardian.stdin.is_some() {
            let _ = self.finish();
        }
    }
}

impl Workspace {
    pub(super) fn path(&self) -> &Path {
        &self.dir
    }

    pub(super) fn close(self) -> anyhow::Result<()> {
        #[cfg(target_os = "linux")]
        {
            let mut group = self.group;
            group.finish()?;
        }
        Ok(())
    }

    pub(super) fn command(&self, executable: &Path) -> Command {
        self.command_with_file_limit(executable, None)
    }

    pub(super) fn command_with_file_limit(
        &self,
        executable: &Path,
        file_limit: Option<u64>,
    ) -> Command {
        let mut cmd = Command::from(worker_command(executable));
        #[cfg(target_os = "linux")]
        self.group.attach(&mut cmd, file_limit);
        #[cfg(not(target_os = "linux"))]
        let _ = file_limit;
        let root = self.path();
        cmd.current_dir(root.join("source"))
            .env("PATH", "/usr/bin")
            .env("HOME", root.join("home"))
            .env("TMPDIR", root.join("tmp"))
            .env("TF_DATA_DIR", root.join("data"))
            .env("TF_CLI_CONFIG_FILE", root.join("cli.tfrc"))
            .env("TF_IN_AUTOMATION", "1")
            .env("GIT_ALLOW_PROTOCOL", "")
            .env("CHECKPOINT_DISABLE", "1")
            .env("AWS_EC2_METADATA_DISABLED", "true")
            .kill_on_drop(true)
            .stdin(Stdio::null())
            .stderr(Stdio::null())
            .stdout(Stdio::null());
        cmd
    }
}

#[cfg(target_os = "linux")]
pub(super) fn workspace() -> anyhow::Result<std::sync::Arc<Workspace>> {
    use std::os::unix::fs::PermissionsExt;

    let dir = tempfile::Builder::new()
        .prefix("forest-preview-")
        .permissions(fs::Permissions::from_mode(0o700))
        .tempdir_in("/dev/shm")?;
    ensure!(
        rustix::fs::statfs(dir.path())?.f_type == 0x0102_1994
            && dir.path().metadata()?.permissions().mode() & 0o777 == 0o700,
        "native preview requires private temporary storage"
    );
    for name in ["data", "home", "inputs", "tmp"] {
        fs::create_dir(dir.path().join(name))?;
    }
    let group = Group::start(dir.path())?;
    // Only the guardian may remove the tree after a process has joined the
    // group. TempDir's unconditionally recursive Drop would defeat the fence.
    Ok(std::sync::Arc::new(Workspace {
        group,
        dir: dir.keep(),
    }))
}

#[cfg(not(target_os = "linux"))]
pub(super) fn workspace() -> anyhow::Result<std::sync::Arc<Workspace>> {
    anyhow::bail!("native previews require Linux tmpfs")
}

pub(super) fn private_file(path: &Path, contents: &[u8]) -> anyhow::Result<()> {
    let mut file = tempfile::NamedTempFile::new_in(path.parent().context("invalid preview path")?)?;
    file.write_all(contents)?;
    file.persist_noclobber(path)?;
    Ok(())
}

pub(super) fn check_inputs(root: &Path, state: &str, lock: &str) -> anyhow::Result<()> {
    for (path, expected) in [
        ("terraform.tfstate", state),
        ("source/.terraform.lock.hcl", lock),
    ] {
        let mut hash = Sha256::new();
        std::io::copy(&mut fs::File::open(root.join(path))?, &mut hash)?;
        ensure!(
            format!("{:x}", hash.finalize()) == expected,
            "preview snapshot or provider lock changed"
        );
    }
    Ok(())
}

pub(super) async fn bounded_output(mut command: Command, limit: u64) -> anyhow::Result<Vec<u8>> {
    let mut child = command.stdout(Stdio::piped()).spawn()?;
    let stdout = child.stdout.take().context("missing preview output pipe")?;
    let (output, ()) = tokio::try_join!(read_bounded(stdout, limit), async {
        ensure!(child.wait().await?.success(), "preview command failed");
        Ok(())
    })?;
    Ok(output)
}

async fn read_bounded(reader: impl AsyncRead + Unpin, limit: u64) -> anyhow::Result<Vec<u8>> {
    let mut output = Vec::new();
    let mut reader = reader.take(limit);
    reader.read_to_end(&mut output).await?;
    ensure!(
        reader.limit() != 0 || reader.into_inner().read(&mut [0]).await? == 0,
        "preview output exceeds limit"
    );
    Ok(output)
}

// The caller has already checked the complete bare-path manifest and exact
// bytes. No CUE, module sources, or rendered inputs enter the configuration.
pub(super) fn stage_moduleless_root<'a>(
    root: &Path,
    files: impl IntoIterator<Item = (&'a str, &'a str)>,
) -> anyhow::Result<()> {
    fs::create_dir(root)?;
    let mut backend = Backend::default();
    for (name, text) in files {
        if name == "forest.cue" {
            continue;
        }
        let path = root.join(name);
        if name.ends_with(".tf")
            && let Some((span, replacement)) = backend.rewrite(name, text, true, true)?
        {
            ensure!(
                replacement != LOCAL_BACKEND || name == "forest_override.tf",
                "unexpected preview HTTP backend location"
            );
            let mut text = text.to_owned();
            text.replace_range(span, replacement);
            private_file(&path, text.as_bytes())?;
        } else {
            private_file(&path, text.as_bytes())?;
        }
    }
    backend.finish()
}

impl Approval {
    pub(super) fn stage(&self, root: &Path, files: Vec<(PathBuf, String)>) -> anyhow::Result<()> {
        stage_files(root, files, &self.files, true)
    }
}

pub(super) fn stage_files(
    root: &Path,
    files: Vec<(PathBuf, String)>,
    pins: &std::collections::BTreeMap<String, String>,
    local: bool,
) -> anyhow::Result<()> {
    ensure!(
        files.len() == pins.len()
            && pins.contains_key(".terraform.lock.hcl")
            && pins.contains_key("forest/config.json"),
        "incomplete preview root"
    );
    let mut backend = Backend::default();
    for (relative, mut text) in files {
        let name = relative.to_str().context("non-UTF8 deployment path")?;
        ensure!(
            name.split('/').all(|c| !matches!(c, "" | "." | ".."))
                && !relative.starts_with(".terraform")
                && !relative.starts_with("terraform.tfstate.d")
                && name != "terraform.tfstate",
            "unapproved deployment file"
        );
        let bytes = forest_domain::native_route::verified_bytes(pins, name, &text)?;
        let path = root.join(&relative);
        fs::create_dir_all(path.parent().context("invalid deployment path")?)?;
        if name.ends_with(".zip") {
            private_file(&path, bytes.as_ref())?;
            continue;
        }
        if !name.contains('/') && !name.starts_with('.') {
            ensure!(
                !name.ends_with(".tf.json") && !name.ends_with(".tofu.json"),
                "native preview requires HCL root configuration"
            );
            if name.ends_with(".tf") || name.ends_with(".tofu") {
                // OpenTofu ignores a .tf when the matching .tofu exists.
                if let Some(base) = name.strip_suffix(".tf") {
                    ensure!(
                        !pins.contains_key(&format!("{base}.tofu")),
                        "shadowed preview configuration"
                    );
                }
                backend.stage(name, &mut text, local)?;
            }
        }
        private_file(&path, text.as_bytes())?;
    }
    backend.finish()
}

// A root can keep a TFC workspace declaration only when a separate override
// replaces it. Remove it from the private copy, never from the approved input.
#[derive(Default)]
struct Backend {
    http_override: Option<bool>,
    legacy: bool,
}

impl Backend {
    fn stage(&mut self, name: &str, text: &mut String, local: bool) -> anyhow::Result<()> {
        if let Some((span, replacement)) = self.rewrite(name, text, local, false)? {
            text.replace_range(span, replacement);
        }
        Ok(())
    }

    fn rewrite(
        &mut self,
        name: &str,
        text: &str,
        local: bool,
        moduleless: bool,
    ) -> anyhow::Result<Option<(Range<usize>, &'static str)>> {
        let stem = name
            .rsplit_once('.')
            .context("missing configuration extension")?
            .0;
        let overlay = stem == "override" || stem.ends_with("_override");
        let body = parse_body(text).map_err(|_| anyhow::anyhow!("invalid preview HCL"))?;
        ensure!(
            !moduleless || body.get_blocks("module").next().is_none(),
            "preview root cannot contain modules"
        );
        let mut declaration = None;
        for terraform in body.get_blocks("terraform") {
            ensure!(
                !terraform.is_labeled(),
                "unexpected preview backend configuration"
            );
            for (kind, block) in ["backend", "cloud"].into_iter().flat_map(|kind| {
                terraform
                    .body
                    .get_blocks(kind)
                    .map(move |block| (kind, block))
            }) {
                ensure!(declaration.is_none(), "conflicting backend declarations");
                let span = block.span().context("missing backend location")?;
                let http =
                    kind == "backend" && block.has_exact_labels(&["http"]) && block.body.is_empty();
                declaration = Some((span, http));
            }
        }
        let Some((span, http)) = declaration else {
            return Ok(None);
        };
        if http {
            ensure!(
                self.http_override.replace(overlay).is_none(),
                "conflicting HTTP backends"
            );
            Ok(local.then_some((span, LOCAL_BACKEND)))
        } else {
            ensure!(
                !overlay && !self.legacy && workspace_only(&text[span.clone()]),
                "unexpected preview backend configuration"
            );
            self.legacy = true;
            Ok(Some((span, "")))
        }
    }

    fn finish(self) -> anyhow::Result<()> {
        ensure!(self.http_override.is_some(), "missing preview HTTP backend");
        ensure!(
            !self.legacy || self.http_override == Some(true),
            "workspace requires an HTTP override"
        );
        Ok(())
    }
}

// Match prepare --native's workspace-only legacy forms. Parse only the small
// declaration; diagnostics must never quote backend values or import IDs.
fn workspace_only(text: &str) -> bool {
    let Ok(body) = text.parse::<hcl::Body>() else {
        return false;
    };
    let Some(block) = body.blocks().next() else {
        return false;
    };
    let cloud = match (block.identifier(), block.labels()) {
        ("cloud", []) => true,
        ("backend", [label]) if label.as_str() == "remote" => false,
        _ => return false,
    };
    let mut attributes = block.body().attributes();
    let mut children = block.body().blocks();
    if attributes
        .next()
        .is_some_and(|a| a.key() != "organization" || !literal(a.expr()))
        || attributes.next().is_some()
    {
        return false;
    }
    let Some(child) = children.next() else {
        return true;
    };
    children.next().is_none() && workspace_block(child, cloud)
}

fn literal(e: &hcl::Expression) -> bool {
    matches!(e, hcl::Expression::String(s) if !s.trim().is_empty())
}

fn workspace_block(child: &hcl::Block, cloud: bool) -> bool {
    if child.identifier() != "workspaces" || !child.labels().is_empty() {
        return false;
    }
    let mut fields = child.body().iter();
    let Some(attr) = fields.next().and_then(hcl::Structure::as_attribute) else {
        return false;
    };
    fields.next().is_none()
        && match (cloud, attr.key(), attr.expr()) {
            (_, "name", value) | (false, "prefix", value) => literal(value),
            (true, "tags", hcl::Expression::Array(tags)) => {
                !tags.is_empty() && tags.iter().all(literal)
            }
            _ => false,
        }
}

// Both the immutable operator mirror and the independently approved lock
// must name the publisher. No direct registry, implicit mirror or cache.
pub(super) fn configure_providers(root: &Path, mirror: &Path) -> anyhow::Result<()> {
    use serde::Deserialize;
    use std::collections::BTreeMap;

    #[derive(Deserialize)]
    struct Lock {
        #[serde(default)]
        provider: BTreeMap<String, Package>,
    }
    #[derive(Deserialize)]
    struct Package {
        version: String,
        hashes: Vec<String>,
    }

    let text = fs::read_to_string(root.join("source/.terraform.lock.hcl"))?;
    let lock: Lock =
        hcl::from_str(&text).map_err(|_| anyhow::anyhow!("invalid preview provider lock"))?;
    for (address, pin) in &lock.provider {
        let mut parts = address.split('/');
        ensure!(
            parts.clone().count() == 3
                && parts.all(|part| !matches!(part, "" | "." | "..")
                    && part
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || b".-_".contains(&b)))
                && semver::Version::parse(&pin.version).is_ok()
                && pin
                    .hashes
                    .iter()
                    .any(|hash| hash.starts_with("h1:") && hash.len() == 47),
            "preview requires an exact provider address, version and h1 checksum"
        );
    }
    // An empty include list means "all". A built-in-only root may see
    // no external packages at all.
    let empty = root.join("empty");
    let mirror = if lock.provider.is_empty() {
        fs::create_dir(&empty)?;
        &empty
    } else {
        mirror
    };
    let include = serde_json::to_string(&lock.provider.keys().collect::<Vec<_>>())?;
    let path = serde_json::to_string(mirror)?;
    private_file(
        &root.join("cli.tfrc"),
        format!("provider_installation {{\n filesystem_mirror {{\n path = {path}\n include = {include}\n }}\n}}\n").as_bytes(),
    )
}

#[cfg(all(test, target_os = "linux"))]
pub(super) mod tests {
    use super::*;
    use std::io::{BufRead, BufReader, Read};
    use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
    use std::os::unix::{ffi::OsStrExt, fs::PermissionsExt, process::ExitStatusExt};

    const HTTP: &str = "terraform {\n  backend \"http\" {}\n}\n";
    const REMOTE: &str = "backend \"remote\" {\n    organization = \"example\"\n    workspaces { name = \"legacy\" }\n  }";

    #[tokio::test]
    async fn private_output_never_returns_a_truncated_document_as_success() {
        assert_eq!(read_bounded(&b"1234"[..], 4).await.unwrap(), b"1234");
        assert!(read_bounded(&b"12345"[..], 4).await.is_err());
    }

    #[test]
    fn override_shadows_only_an_inert_workspace_in_either_staging_order() {
        for workspace in [REMOTE, "cloud {\n    workspaces { tags = [\"dev\"] }\n  }"] {
            for reverse in [false, true] {
                for local in [false, true] {
                    let mut backend = Backend::default();
                    let mut main = format!(
                        "terraform {{\n  {workspace}\n  required_version = \">= 1.0\"\n}}\n"
                    );
                    let mut overlay = HTTP.to_owned();
                    let mut inputs = [
                        ("providers.tf", &mut main),
                        ("forest_override.tf", &mut overlay),
                    ];
                    if reverse {
                        inputs.reverse();
                    }
                    for (name, text) in inputs {
                        backend.stage(name, text, local).unwrap();
                    }
                    backend.finish().unwrap();
                    assert_eq!(
                        main,
                        "terraform {\n  \n  required_version = \">= 1.0\"\n}\n"
                    );
                    assert_eq!(
                        overlay,
                        if local {
                            HTTP.replace("backend \"http\" {}", LOCAL_BACKEND)
                        } else {
                            HTTP.to_owned()
                        }
                    );
                }
            }
        }
    }

    #[test]
    fn legacy_backends_require_a_real_empty_http_override_and_no_credentials() {
        let stage = |legacy: &str, overlay: &str, http: &str| -> anyhow::Result<()> {
            let mut backend = Backend::default();
            backend.stage(
                "providers.tf",
                &mut format!("terraform {{\n{legacy}\n}}"),
                true,
            )?;
            backend.stage(overlay, &mut http.to_owned(), true)?;
            backend.finish()
        };
        assert!(stage(REMOTE, "main.tf", HTTP).is_err());
        assert!(stage(REMOTE, "forest_override.tf", "").is_err());
        assert!(stage(REMOTE, "forest_override.tf", &HTTP.repeat(2)).is_err());
        for other in [
            "backend \"local\" {}",
            "backend \"remote\" { token = var.token }",
            "cloud { hostname = \"example.org\" }",
            "backend \"http\" { address = \"x\" }",
            "backend \"remote\" { organization = var.org }",
        ] {
            assert!(stage(other, "override.tofu", HTTP).is_err());
        }
        assert!(stage(&format!("{REMOTE}\n{REMOTE}"), "override.tf", HTTP).is_err());
    }

    pub(in super::super) fn run_subreaper_fixture(name: &str) -> bool {
        use std::os::unix::process::CommandExt;

        const SUBREAPER: &str = "FOREST_TEST_NONREAPING_SUBREAPER";
        if std::env::var_os(SUBREAPER).is_some() {
            return true;
        }

        let mut fixture = worker_command(std::env::current_exe().unwrap());
        fixture
            .args(["--exact", name.split_once("::").unwrap().1, "--nocapture"])
            .env(SUBREAPER, "1");
        // SAFETY: this changes only the fresh fixture process. Adoption stays
        // enabled across exec, without affecting other libtest tests.
        unsafe {
            fixture.pre_exec(|| {
                if libc::prctl(libc::PR_SET_CHILD_SUBREAPER, 1, 0, 0, 0) == -1 {
                    return Err(std::io::Error::last_os_error());
                }
                Ok(())
            });
        }
        assert!(fixture.status().unwrap().success());
        false
    }

    pub(in super::super) fn reap_adopted_zombie(pid: i32) {
        let stat = match fs::read_to_string(format!("/proc/{pid}/stat")) {
            Ok(stat) => stat,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return,
            Err(error) => panic!("read the descendant's stat: {error}"),
        };
        let (_, fields) = stat.rsplit_once(") ").unwrap();
        let mut fields = fields.split_whitespace();
        assert_eq!(fields.next(), Some("Z"));
        assert_eq!(
            fields.next().unwrap().parse::<u32>().unwrap(),
            std::process::id()
        );
        // SAFETY: this exact PID is an unreaped child of this test process.
        assert_eq!(unsafe { libc::waitpid(pid, std::ptr::null_mut(), 0) }, pid);
    }

    fn run_until_killed() {
        let sentinel = super::super::super::sentinel();
        let work = workspace().unwrap();
        fs::create_dir(work.path().join("source")).unwrap();
        private_file(&work.path().join("terraform.tfstate"), b"state").unwrap();
        println!("\nVOLUME={}", work.path().display());
        let script = format!(
            "[ ! -e /proc/self/fd/{} ]; [ -r ../terraform.tfstate ]; \
             echo plan > ../review.tfplan; printf 'plan) Z 0\\nworker' > /proc/self/comm; \
             /usr/bin/sleep 30 & echo $!; wait",
            sentinel.as_raw_fd()
        );
        work.command(Path::new("/bin/sh"))
            .into_std()
            .args(["-ec", &script])
            .stdout(Stdio::inherit())
            .status()
            .unwrap();
        panic!("plan exited before worker was killed");
    }

    #[test]
    fn worker_loss_stops_the_plan_and_descendant_and_removes_private_files() {
        const CHILD: &str = "FOREST_TEST_WORKER_LOSS";
        if std::env::var_os(CHILD).is_some() {
            return run_until_killed();
        }
        let name = concat!(
            module_path!(),
            "::worker_loss_stops_the_plan_and_descendant_and_removes_private_files"
        );
        if !run_subreaper_fixture(name) {
            return;
        }
        let mut worker = worker_command(std::env::current_exe().unwrap())
            .args(["--exact", name.split_once("::").unwrap().1, "--nocapture"])
            .env(CHILD, "1")
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let mut pipe = BufReader::new(worker.stdout.take().unwrap());
        let volume = pipe
            .by_ref()
            .lines()
            .find_map(|line| line.unwrap().strip_prefix("VOLUME=").map(PathBuf::from))
            .expect("worker failed to stage its private plan");
        let mut ready = String::new();
        pipe.read_line(&mut ready).unwrap();
        let descendant = ready.trim().parse::<i32>().unwrap();
        assert_eq!(
            fs::read(volume.join("terraform.tfstate")).unwrap(),
            b"state"
        );
        assert_eq!(fs::read(volume.join("review.tfplan")).unwrap(), b"plan\n");
        let path = std::ffi::CString::new(volume.as_os_str().as_bytes()).unwrap();
        // SAFETY: inotify returns a new descriptor; the path remains live.
        let fd = unsafe {
            let fd = libc::inotify_init1(libc::IN_CLOEXEC | libc::IN_NONBLOCK);
            assert!(fd >= 0);
            let fd = OwnedFd::from_raw_fd(fd);
            assert!(
                libc::inotify_add_watch(fd.as_raw_fd(), path.as_ptr(), libc::IN_DELETE_SELF) >= 0
            );
            fd
        };
        worker.kill().unwrap();
        assert_eq!(worker.wait().unwrap().signal(), Some(libc::SIGKILL));
        // Both the engine and its sleeping descendant hold the output pipe.
        let mut poll = libc::pollfd {
            fd: pipe.get_ref().as_raw_fd(),
            events: libc::POLLIN,
            revents: 0,
        };
        // SAFETY: a single valid, writable entry throughout poll.
        assert_eq!(unsafe { libc::poll(&mut poll, 1, 5000) }, 1);
        assert_ne!(poll.revents & libc::POLLHUP, 0);
        // Group quiescence and directory deletion are separate steps.
        poll.fd = fd.as_raw_fd();
        // SAFETY: a single valid, writable entry throughout poll.
        assert_eq!(unsafe { libc::poll(&mut poll, 1, 5000) }, 1);
        assert_ne!(poll.revents & libc::POLLIN, 0);
        assert!(!volume.try_exists().unwrap());
        reap_adopted_zombie(descendant);
    }

    #[tokio::test]
    async fn a_capped_child_cannot_create_an_oversized_file() {
        let work = workspace().unwrap();
        fs::create_dir(work.path().join("source")).unwrap();
        let status = work
            .command_with_file_limit(Path::new("/bin/sh"), Some(8 * 1024))
            .args(["-c", "exec /usr/bin/head -c 8193 /dev/zero > ../oversize"])
            .status()
            .await
            .unwrap();
        assert!(!status.success());
        assert_eq!(
            fs::metadata(work.path().join("oversize")).unwrap().len(),
            8192
        );
        std::sync::Arc::try_unwrap(work)
            .ok()
            .unwrap()
            .close()
            .unwrap();
    }

    fn locked_provider(version: &str, hash: &str) -> String {
        format!(
            r#"provider "registry.opentofu.org/example/demo" {{
  version = "{version}"
  hashes = ["{hash}"]
}}"#
        )
    }

    #[test]
    fn a_provider_range_or_archive_only_lock_cannot_select_an_unpacked_provider() {
        let work = workspace().unwrap();
        let source = work.path().join("source");
        fs::create_dir(&source).unwrap();
        for lock in [
            locked_provider(">= 1.0", "h1:AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA="),
            locked_provider("1.0.0", &format!("zh:{}", "a".repeat(64))),
        ] {
            fs::write(source.join(".terraform.lock.hcl"), lock).unwrap();
            assert!(configure_providers(work.path(), Path::new(PROVIDERS)).is_err());
        }
    }

    #[tokio::test]
    #[ignore = "set FOREST_TEST_OPENTOFU to OpenTofu 1.13.11"]
    async fn init_rejects_an_unpacked_package_that_does_not_match_the_reviewed_h1() {
        let work = workspace().unwrap();
        let source = work.path().join("source");
        fs::create_dir(&source).unwrap();
        fs::write(
            source.join(".terraform.lock.hcl"),
            locked_provider("1.0.0", "h1:AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA="),
        )
        .unwrap();
        fs::write(
            source.join("main.tf"),
            "terraform {\n required_providers {\n demo = { source = \"example/demo\", version = \"1.0.0\" }\n }\n}",
        )
        .unwrap();
        let mirror = work.path().join("providers");
        let package = mirror.join("registry.opentofu.org/example/demo/1.0.0/linux_amd64");
        fs::create_dir_all(&package).unwrap();
        fs::write(package.join("terraform-provider-demo_v1.0.0"), b"changed").unwrap();
        configure_providers(work.path(), &mirror).unwrap();
        let tofu = std::env::var_os("FOREST_TEST_OPENTOFU").unwrap();
        let output = work
            .command(Path::new(&tofu))
            .args(["init", "-input=false", "-lockfile=readonly", "-no-color"])
            .stderr(Stdio::piped())
            .output()
            .await
            .unwrap();
        assert!(!output.status.success());
        let error = String::from_utf8_lossy(&output.stderr);
        assert!(error.contains("checksum"), "{error}");
    }

    #[test]
    fn read_only_mode_does_not_make_a_worker_owned_catalog_immutable() {
        let catalog = tempfile::tempdir().unwrap();
        let executable = catalog.path().join("tofu");
        fs::write(&executable, b"worker-owned").unwrap();
        fs::set_permissions(&executable, fs::Permissions::from_mode(0o555)).unwrap();
        assert!(immutable(&executable).is_err());
    }
}
