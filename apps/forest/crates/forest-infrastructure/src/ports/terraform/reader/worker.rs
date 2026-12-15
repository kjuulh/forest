use std::{
    fs,
    io::Write,
    path::{Path, PathBuf},
    process::Stdio,
};

use anyhow::{Context, ensure};
use hcl::edit::{Span, parser::parse_body};
use tokio::process::Command;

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
    dir: tempfile::TempDir,
}

// Keep the group leader alive (and its PID reserved) across all phases.
// Only the worker holds the write end. Even SIGKILL of the worker closes
// the pipe; the helper then removes the tree and kills its own job group.
// This assumes trusted programs that don't detach from the process group.
#[cfg(target_os = "linux")]
struct Group(std::process::Child);

#[cfg(target_os = "linux")]
impl Group {
    fn start(dir: &Path) -> anyhow::Result<Self> {
        use std::os::unix::process::CommandExt;

        let child = worker_command("/bin/sh")
            .process_group(0)
            .current_dir("/")
            .args([
                "-c",
                r#"read -r done || /bin/rm -rf -- "$1"; kill -KILL 0"#,
                "preview-cleanup",
            ])
            .arg(dir)
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()?;
        Ok(Self(child))
    }

    fn attach(&self, command: &mut Command) {
        use std::os::unix::process::CommandExt;

        command.as_std_mut().process_group(self.0.id() as i32);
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
                if libc::getppid() as u32 != owner {
                    return Err(std::io::Error::from_raw_os_error(libc::ESRCH));
                }
                Ok(())
            });
        }
    }

    fn finish(mut self) -> anyhow::Result<()> {
        use std::os::unix::process::ExitStatusExt;

        let id = self.0.id() as i32;
        self.0.stdin.as_mut().unwrap().write_all(b"done\n")?;
        ensure!(
            self.0.wait()?.signal() == Some(libc::SIGKILL),
            "preview group teardown failed"
        );
        // SAFETY: signal zero only tests group existence. Any uncertainty
        // (including descendants still exiting) keeps the durable lock held.
        ensure!(
            unsafe { libc::kill(-id, 0) } == -1
                && std::io::Error::last_os_error().raw_os_error() == Some(libc::ESRCH),
            "preview processes remain"
        );
        Ok(())
    }
}

#[cfg(target_os = "linux")]
impl Drop for Group {
    fn drop(&mut self) {
        // wait in finish consumes stdin and releases the PID. Until then
        // we still own the group, even if the helper itself has died.
        if self.0.stdin.is_some() {
            // SAFETY: the unreaped child reserves this private group ID.
            unsafe { libc::kill(-(self.0.id() as i32), libc::SIGKILL) };
            let _ = self.0.wait();
        }
    }
}

impl Workspace {
    pub(super) fn path(&self) -> &Path {
        self.dir.path()
    }

    pub(super) fn close(self) -> anyhow::Result<()> {
        // Keep the worker-loss helper armed until deletion has succeeded.
        self.dir.close()?;
        #[cfg(target_os = "linux")]
        self.group.finish()?;
        Ok(())
    }

    pub(super) fn command(&self, executable: &Path) -> Command {
        let mut cmd = Command::from(worker_command(executable));
        #[cfg(target_os = "linux")]
        self.group.attach(&mut cmd);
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
    let group = Group::start(dir.path())?;
    for name in ["data", "home", "inputs", "tmp"] {
        fs::create_dir(dir.path().join(name))?;
    }
    Ok(std::sync::Arc::new(Workspace { group, dir }))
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

impl Approval {
    pub(super) fn stage(&self, root: &Path, files: Vec<(PathBuf, String)>) -> anyhow::Result<()> {
        ensure!(
            files.len() == self.files.len()
                && self.files.contains_key(".terraform.lock.hcl")
                && self.files.contains_key("forest/config.json"),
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
            let bytes = forest_domain::native_route::verified_bytes(&self.files, name, &text)?;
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
                            !self.files.contains_key(&format!("{base}.tofu")),
                            "shadowed preview configuration"
                        );
                    }
                    backend.stage(name, &mut text, true)?;
                }
            }
            private_file(&path, text.as_bytes())?;
        }
        backend.finish()
    }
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
        let stem = name
            .rsplit_once('.')
            .context("missing configuration extension")?
            .0;
        let overlay = stem == "override" || stem.ends_with("_override");
        let body = parse_body(text).map_err(|_| anyhow::anyhow!("invalid preview HCL"))?;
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
            return Ok(());
        };
        if http {
            ensure!(
                self.http_override.replace(overlay).is_none(),
                "conflicting HTTP backends"
            );
            if local {
                text.replace_range(span, LOCAL_BACKEND);
            }
        } else {
            ensure!(
                !overlay && !self.legacy && workspace_only(&text[span.clone()]),
                "unexpected preview backend configuration"
            );
            self.legacy = true;
            text.replace_range(span, "");
        }
        Ok(())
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
mod tests {
    use super::*;
    use std::io::{BufRead, BufReader, Read};
    use std::os::fd::AsRawFd;
    use std::os::unix::{fs::PermissionsExt, process::ExitStatusExt};

    const HTTP: &str = "terraform {\n  backend \"http\" {}\n}\n";
    const REMOTE: &str = "backend \"remote\" {\n    organization = \"example\"\n    workspaces { name = \"legacy\" }\n  }";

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

    fn run_until_killed() {
        let sentinel = super::super::super::sentinel();
        let work = workspace().unwrap();
        fs::create_dir(work.path().join("source")).unwrap();
        private_file(&work.path().join("terraform.tfstate"), b"state").unwrap();
        println!("\nVOLUME={}", work.path().display());
        let script = format!(
            "[ ! -e /proc/self/fd/{} ]; [ -r ../terraform.tfstate ]; \
             echo plan > ../review.tfplan; /usr/bin/sleep 30 & echo ready; wait",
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
        assert_eq!(ready, "ready\n");
        assert_eq!(
            fs::read(volume.join("terraform.tfstate")).unwrap(),
            b"state"
        );
        assert_eq!(fs::read(volume.join("review.tfplan")).unwrap(), b"plan\n");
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
        assert!(!volume.try_exists().unwrap());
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
