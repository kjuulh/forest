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
use super::{Approval, CATALOG, Preview, digest};

const BWRAP: &str = "/usr/bin/bwrap";
const LOCAL_BACKEND: &str = r#"backend "local" { path = "/memory/terraform.tfstate" }"#;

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
    use rustix::fs::{Access, AtFlags, CWD, accessat};

    operator_path(Path::new(BWRAP), false)?;
    operator_path(Path::new(CATALOG), true)?;
    accessat(CWD, BWRAP, Access::EXEC_OK, AtFlags::EACCESS).context("bubblewrap unavailable")?;

    // OpenTofu::select itself invokes `version`. Check the small operator
    // catalog before selection, not just the executable after verification.
    let mut pending = vec![PathBuf::from(CATALOG)];
    while let Some(dir) = pending.pop() {
        for entry in fs::read_dir(dir)? {
            let path = entry?.path();
            if immutable(&path)?.is_dir() {
                pending.push(path);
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
    path: PathBuf,
    #[cfg(target_os = "linux")]
    _mount: fs::File,
    #[cfg(target_os = "linux")]
    namespaces: std::sync::Arc<Namespaces>,
}

#[cfg(target_os = "linux")]
struct Namespaces {
    user: fs::File,
    mount: fs::File,
}

impl Workspace {
    pub(super) fn path(&self) -> &Path {
        &self.path
    }

    #[cfg(target_os = "linux")]
    fn enter(&self, cmd: &mut Command) {
        use std::os::fd::AsRawFd;

        let ns = self.namespaces.clone();
        let owner = std::process::id();
        // SAFETY: only syscalls and errno access in the forked child. The
        // handles stay valid through setns and worker_command marks them CLOEXEC.
        unsafe {
            cmd.pre_exec(move || {
                if libc::setns(ns.user.as_raw_fd(), libc::CLONE_NEWUSER) == -1
                    || libc::setns(ns.mount.as_raw_fd(), libc::CLONE_NEWNS) == -1
                    || libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGKILL, 0, 0, 0) == -1
                {
                    return Err(std::io::Error::last_os_error());
                }
                // Cover death between fork and bubblewrap's --die-with-parent.
                if libc::getppid() as u32 != owner {
                    return Err(std::io::Error::from_raw_os_error(libc::ESRCH));
                }
                Ok(())
            });
        }
    }
}

#[cfg(target_os = "linux")]
fn private_mount() -> anyhow::Result<Workspace> {
    use std::io::{BufRead, BufReader};
    use std::os::{fd::AsRawFd, unix::fs::MetadataExt};

    // Make a private copy of the mount layout for the subsequent bubblewrap
    // invocations. They need a writable procfs for uid maps and working devices.
    // No job bytes or grants enter this helper. It exits before staging; only
    // open kernel handles retain the volume, including across init/plan/show.
    let mut helper = worker_command(BWRAP)
        .current_dir("/")
        .args([
            "--unshare-user",
            "--new-session",
            "--die-with-parent",
            "--ro-bind",
            "/",
            "/",
            "--dev-bind",
            "/proc",
            "/proc",
            "--dev-bind",
            "/dev",
            "/dev",
            "--perms",
            "0700",
            "--tmpfs",
            "/dev/shm",
            "--",
            "/bin/sh",
            "-c",
            "echo $$; read -r line || :",
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()?;
    // The setup shell shares our PID namespace. Keep it blocked on stdin
    // until we hold the exact namespaces and the root of their tmpfs.
    let handles = (|| -> anyhow::Result<_> {
        let mut line = String::new();
        BufReader::new(helper.stdout.take().context("missing setup pipe")?).read_line(&mut line)?;
        let pid = line.trim().parse::<u32>().context("missing mount owner")?;
        let proc = PathBuf::from(format!("/proc/{pid}"));
        let ns = Namespaces {
            user: fs::File::open(proc.join("ns/user"))?,
            mount: fs::File::open(proc.join("ns/mnt"))?,
        };
        Ok((ns, fs::File::open(proc.join("root/dev/shm"))?))
    })();
    // wait closes stdin even on setup failure. Never keep a reaper alive.
    ensure!(helper.wait()?.success(), "preview mount setup failed");
    let (ns, mount) = handles?;
    let meta = mount.metadata()?;
    ensure!(
        rustix::fs::fstatfs(&mount)?.f_type == 0x0102_1994
            && meta.dev() != fs::metadata("/dev/shm")?.dev()
            && meta.mode() & 0o777 == 0o700,
        "native preview requires a private tmpfs"
    );
    let path = PathBuf::from(format!("/proc/self/fd/{}", mount.as_raw_fd()))
        .join(uuid::Uuid::now_v7().to_string());
    fs::create_dir(&path)?;
    Ok(Workspace {
        path,
        _mount: mount,
        namespaces: std::sync::Arc::new(ns),
    })
}

#[cfg(target_os = "linux")]
pub(super) fn workspace() -> anyhow::Result<std::sync::Arc<Workspace>> {
    let work = private_mount()?;
    for name in ["data", "memory", "inputs"] {
        fs::create_dir(work.path().join(name))?;
    }
    private_file(
        &work.path().join("cli.tfrc"),
        b"provider_installation {\n filesystem_mirror { path = \"/providers\" }\n}\n",
    )?;
    Ok(std::sync::Arc::new(work))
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
        let mut rebound = false;
        for (relative, mut text) in files {
            let name = relative.to_str().context("non-UTF8 deployment path")?;
            ensure!(
                name.split('/').all(|c| !matches!(c, "" | "." | ".."))
                    && !relative.starts_with(".terraform")
                    && !relative.starts_with("terraform.tfstate.d")
                    && name != "terraform.tfstate"
                    && self.files.get(name) == Some(&digest(text.as_bytes())),
                "unapproved deployment file"
            );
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
                    rebind_backend(&mut text, &mut rebound)?;
                }
            }
            let path = root.join(relative);
            fs::create_dir_all(path.parent().context("invalid deployment path")?)?;
            private_file(&path, text.as_bytes())?;
        }
        ensure!(rebound, "missing preview HTTP backend");
        Ok(())
    }
}

fn rebind_backend(text: &mut String, rebound: &mut bool) -> anyhow::Result<()> {
    let body = parse_body(text).map_err(|_| anyhow::anyhow!("invalid preview HCL"))?;
    for terraform in body.get_blocks("terraform") {
        ensure!(
            !terraform.is_labeled() && !terraform.body.has_blocks("cloud"),
            "unexpected preview backend configuration"
        );
        for backend in terraform.body.get_blocks("backend") {
            ensure!(
                !*rebound && backend.has_exact_labels(&["http"]) && backend.body.is_empty(),
                "native preview requires one empty HTTP backend"
            );
            // Preserve all other source bytes, including templates and heredocs.
            text.replace_range(
                backend.span().context("missing backend location")?,
                LOCAL_BACKEND,
            );
            *rebound = true;
        }
    }
    Ok(())
}

pub(super) enum Phase {
    Init,
    Plan,
    Show,
}

impl Preview {
    pub(super) fn command(&self, phase: Phase) -> Command {
        let mut cmd = Command::from(worker_command(BWRAP));
        #[cfg(target_os = "linux")]
        self.work.enter(&mut cmd);
        let work = Path::new("/dev/shm").join(self.work.path().file_name().unwrap());
        cmd.env("PATH", "/usr/bin")
            .env("HOME", "/home/preview")
            .env("TF_DATA_DIR", "/data")
            .env("TF_CLI_CONFIG_FILE", "/cli.tfrc")
            .env("TF_IN_AUTOMATION", "1")
            .env("GIT_ALLOW_PROTOCOL", "")
            .env("CHECKPOINT_DISABLE", "1")
            .env("AWS_EC2_METADATA_DISABLED", "true")
            .arg("--unshare-all");
        if matches!(phase, Phase::Plan) {
            cmd.arg("--share-net");
        }
        cmd.args([
            "--new-session",
            "--die-with-parent",
            "--proc",
            "/proc",
            "--dev",
            "/dev",
            "--tmpfs",
            "/tmp",
            "--dir",
            "/home/preview",
            "--ro-bind",
            "/usr",
            "/usr",
            "--tmpfs",
            "/usr/local",
            "--symlink",
            "usr/bin",
            "/bin",
            "--symlink",
            "usr/lib",
            "/lib",
            "--symlink",
            "usr/lib",
            "/lib64",
            "--ro-bind",
            "/etc/ssl",
            "/etc/ssl",
            "--ro-bind-try",
            "/etc/ca-certificates",
            "/etc/ca-certificates",
            "--ro-bind",
            "/etc/resolv.conf",
            "/etc/resolv.conf",
        ])
        .arg("--ro-bind")
        .arg(&self.providers)
        .arg("/providers")
        .arg("--ro-bind")
        .arg(self.engine.executable())
        .arg("/tofu")
        .arg("--ro-bind")
        .arg(work.join("source"))
        .arg("/root")
        .arg("--ro-bind")
        .arg(work.join("cli.tfrc"))
        .arg("/cli.tfrc")
        .arg(if matches!(phase, Phase::Init) {
            "--bind"
        } else {
            "--ro-bind"
        })
        .arg(work.join("data"))
        .arg("/data");
        match phase {
            Phase::Init => {
                cmd.args(["--tmpfs", "/memory"]);
            }
            Phase::Plan => {
                cmd.arg("--bind").arg(work.join("memory")).arg("/memory");
                cmd.arg("--ro-bind").arg(work.join("inputs")).arg("/inputs");
            }
            Phase::Show => {
                cmd.arg("--ro-bind").arg(work.join("memory")).arg("/memory");
            }
        }
        // Init also needs the exact snapshot for dependencies that occur only
        // in state. Missing state is a mount failure, never an empty-state plan.
        if !matches!(phase, Phase::Show) {
            cmd.arg("--ro-bind")
                .arg(work.join("terraform.tfstate"))
                .arg("/memory/terraform.tfstate");
        }
        cmd.args(["--chdir", "/root"])
            .kill_on_drop(true)
            .stdin(Stdio::null())
            .stderr(Stdio::null())
            .stdout(Stdio::null());
        cmd
    }
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::*;
    use std::io::{BufRead, BufReader, Read};
    use std::os::fd::{AsRawFd, FromRawFd};
    use std::os::unix::{fs::PermissionsExt, process::ExitStatusExt};

    fn run_until_killed() {
        let sentinel = super::super::super::sentinel();
        let work = workspace().unwrap();
        fs::create_dir(work.path().join("source")).unwrap();
        private_file(&work.path().join("terraform.tfstate"), b"state").unwrap();
        let preview = Preview {
            approval: super::super::tests::approval(),
            grants: Vec::new(),
            engine: super::super::OpenTofu {
                executable: "/usr/bin/sh".into(),
                identity: "test".into(),
            },
            providers: "/etc/ssl".into(),
            work,
        };
        let mut plan = preview.command(Phase::Plan).into_std();
        let script = format!(
            "[ ! -e /proc/self/fd/{} ]; [ -r /memory/terraform.tfstate ]; \
             [ ! -e /memory/review.tfplan ]; echo plan > /memory/review.tfplan; \
             echo ready; exec /usr/bin/sleep 30",
            sentinel.as_raw_fd()
        );
        let mut child = plan
            .args(["--", "/tofu", "-ec", &script])
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit())
            .spawn()
            .unwrap();
        let mut ready = String::new();
        BufReader::new(child.stdout.take().unwrap())
            .read_line(&mut ready)
            .unwrap();
        assert_eq!(ready, "ready\n");
        println!("\nVOLUME={}", preview.work.path().display());
        child.wait().unwrap();
        panic!("plan exited before worker was killed");
    }

    #[test]
    #[ignore = "requires Linux bubblewrap and unprivileged user namespaces"]
    fn worker_loss_unmounts_state_and_plan_before_restart() {
        const CHILD: &str = "FOREST_TEST_WORKER_LOSS";
        if std::env::var_os(CHILD).is_some() {
            return run_until_killed();
        }
        let name = concat!(
            module_path!(),
            "::worker_loss_unmounts_state_and_plan_before_restart"
        );
        for _ in 0..2 {
            let mut worker = worker_command(std::env::current_exe().unwrap())
                .args([
                    "--exact",
                    name.split_once("::").unwrap().1,
                    "--ignored",
                    "--nocapture",
                ])
                .env(CHILD, "1")
                .stdout(Stdio::piped())
                .spawn()
                .unwrap();
            let path = BufReader::new(worker.stdout.take().unwrap())
                .lines()
                .find_map(|line| line.unwrap().strip_prefix("VOLUME=").map(str::to_owned))
                .expect("worker failed to stage its private plan");
            let volume =
                PathBuf::from(path.replace("/proc/self/", &format!("/proc/{}/", worker.id())));
            assert_eq!(
                fs::read(volume.join("terraform.tfstate")).unwrap(),
                b"state"
            );
            assert_eq!(
                fs::read(volume.join("memory/review.tfplan")).unwrap(),
                b"plan\n"
            );
            // /proc/PID disappearing alone proves nothing. Watch the actual
            // tmpfs superblock, without holding the mount open ourselves.
            let name = std::ffi::CString::new(volume.as_os_str().as_encoded_bytes()).unwrap();
            // SAFETY: fresh descriptor transferred once; the pathname is NUL terminated.
            let mut watch = unsafe {
                let fd = libc::inotify_init1(libc::IN_CLOEXEC | libc::IN_NONBLOCK);
                assert!(fd >= 0);
                let file = fs::File::from_raw_fd(fd);
                assert!(libc::inotify_add_watch(fd, name.as_ptr(), libc::IN_DELETE_SELF) >= 0);
                file
            };
            worker.kill().unwrap();
            assert_eq!(worker.wait().unwrap().signal(), Some(libc::SIGKILL));
            let mut poll = libc::pollfd {
                fd: watch.as_raw_fd(),
                events: libc::POLLIN,
                revents: 0,
            };
            // SAFETY: the single entry is valid and writable throughout poll.
            assert_eq!(unsafe { libc::poll(&mut poll, 1, 5000) }, 1);
            let mut event = [0; size_of::<libc::inotify_event>()];
            watch.read_exact(&mut event).unwrap();
            let mask = u32::from_ne_bytes(event[4..8].try_into().unwrap());
            assert_ne!(mask & libc::IN_UNMOUNT, 0);
        }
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
