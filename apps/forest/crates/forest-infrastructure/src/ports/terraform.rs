use std::{
    fs::File,
    io,
    path::{Path, PathBuf},
};

use anyhow::{Context, ensure};
use semver::Version;
use serde::Deserialize;
use sha2::{Digest, Sha256};
use tokio::io::AsyncReadExt;
use uuid::Uuid;

mod local_backend;
mod module_mirror;
mod private_inputs;
pub mod reader;
pub use local_backend::use_disposable_backend;
pub use module_mirror::{
    MODULE_CATALOG, MODULE_MIRROR_KEY, ModuleMirror, NORMAL_MODULE_CATALOG,
    NORMAL_MODULE_MIRROR_KEY, stage_normal_modules,
};
pub use private_inputs::{private_input_names, require_ephemeral_inputs};

/// Check a GitHub deployment without a mirror before OpenTofu can fetch
/// module code. Nested calls must stay inside the verified package too.
pub fn require_local_modules(root: &Path) -> anyhow::Result<()> {
    module_mirror::stage_modules(root, None)
}

pub const PROFILE_KEY: &str = "forest_opentofu_versions";
pub const CATALOG: &str = "/usr/local/share/forest/opentofu/linux_amd64";

fn worker_command(program: impl AsRef<std::ffi::OsStr>) -> std::process::Command {
    let mut command = std::process::Command::new(program);
    command.env_clear();
    #[cfg(target_os = "linux")]
    {
        use std::os::unix::process::CommandExt;

        // SAFETY: the post-fork child only issues syscalls and reads errno.
        // Mark, rather than close, so spawn can still report an exec failure.
        unsafe {
            command.pre_exec(|| {
                if libc::prctl(libc::PR_SET_NO_NEW_PRIVS, 1, 0, 0, 0) == -1
                    || libc::syscall(
                        libc::SYS_close_range,
                        3u32,
                        u32::MAX,
                        libc::CLOSE_RANGE_CLOEXEC,
                    ) == -1
                {
                    return Err(io::Error::last_os_error());
                }
                Ok(())
            });
        }
    }
    command
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Binding {
    project_id: Uuid,
    environment: String,
    // A bad version must not interrupt a different project on this destination.
    #[serde(default)]
    version: serde_json::Value,
}

#[derive(Debug)]
pub struct OpenTofu {
    executable: PathBuf,
    identity: String,
}

impl OpenTofu {
    pub fn executable(&self) -> &Path {
        &self.executable
    }

    pub fn identity(&self) -> &str {
        &self.identity
    }

    /// Resolve once per job. Only the operator can publish the read-only mirror;
    /// the binding supplies neither a path nor a digest.
    pub async fn select(
        catalog: &Path,
        bindings: Option<&str>,
        project_id: Uuid,
        environment: &str,
    ) -> anyhow::Result<Option<Self>> {
        let Some(raw) = bindings.filter(|s| !s.is_empty()) else {
            return Ok(None);
        };
        let bindings: Vec<Binding> = serde_json::from_str(raw)
            .map_err(|_| anyhow::anyhow!("invalid {PROFILE_KEY}: expected project_id, environment and an exact version per binding"))?;
        let mut matches = bindings
            .into_iter()
            .filter(|b| b.project_id == project_id && b.environment == environment);
        let Some(binding) = matches.next() else {
            return Ok(None);
        };
        ensure!(matches.next().is_none(), "duplicate {PROFILE_KEY} binding");
        let version = binding
            .version
            .as_str()
            .and_then(|value| Version::parse(value).ok())
            .with_context(|| format!("{PROFILE_KEY} requires an exact version"))?;
        ensure!(
            version.pre.is_empty() && version.build.is_empty(),
            "{PROFILE_KEY} requires a stable release"
        );
        ensure!(
            cfg!(all(target_os = "linux", target_arch = "x86_64")),
            "the OpenTofu catalog requires linux_amd64"
        );
        let root = catalog.to_owned();
        tokio::task::spawn_blocking(move || Self::verify(&root, version))
            .await?
            .map(Some)
    }

    fn verify(catalog: &Path, version: Version) -> anyhow::Result<Self> {
        let engine = Self::verify_catalog(catalog, &version, None)?;
        let output = worker_command(engine.executable())
            .env("CHECKPOINT_DISABLE", "1")
            .current_dir("/")
            .arg("version")
            .output()?;
        ensure!(
            output.status.success() && Self::reports_version(&output.stdout, &version.to_string()),
            "catalog binary is not OpenTofu {version} for linux_amd64"
        );
        Ok(engine)
    }

    fn reports_version(output: &[u8], version: &str) -> bool {
        let Ok(report) = std::str::from_utf8(output) else {
            return false;
        };
        let mut lines = report.lines();
        lines
            .next()
            .and_then(|line| line.strip_prefix("OpenTofu v"))
            == Some(version)
            && lines.next() == Some("on linux_amd64")
    }

    fn verify_catalog(
        catalog: &Path,
        version: &Version,
        attested_sha256: Option<&str>,
    ) -> anyhow::Result<Self> {
        let index = catalog.join("versions").join(version.to_string());
        let expected = std::fs::read_to_string(index).with_context(|| {
            format!("OpenTofu {version} is not available in the runner catalog")
        })?;
        let digest = expected.trim();
        ensure!(
            digest.len() == 64 && digest.bytes().all(|b| b.is_ascii_hexdigit()),
            "invalid OpenTofu catalog SHA-256"
        );
        ensure!(
            attested_sha256.is_none_or(|expected| expected == digest),
            "OpenTofu catalog does not match the engine pin"
        );
        let executable = catalog.join("sha256").join(digest).join("tofu");
        let mut hash = Sha256::new();
        io::copy(
            &mut File::open(&executable).context("open mirrored OpenTofu")?,
            &mut hash,
        )?;
        ensure!(
            format!("{:x}", hash.finalize()) == digest,
            "OpenTofu catalog SHA-256 mismatch"
        );
        Ok(Self {
            executable,
            identity: format!("opentofu-{version} linux_amd64 sha256:{digest}"),
        })
    }
}

// The policy digest already covers these bytes. Legacy plans stay byte-for-byte
// unchanged. A catalog plan cannot be restored under a different or absent pin.
const PLAN_PREFIX: &[u8] = b"forest-opentofu-v1\0";
const MODULE_PLAN_PREFIX: &[u8] = b"forest-modules-v1\0";

pub async fn read_plan(path: &Path, engine: Option<&OpenTofu>) -> anyhow::Result<Vec<u8>> {
    read_plan_with_modules(path, engine, None).await
}

pub async fn read_plan_with_modules(
    path: &Path,
    engine: Option<&OpenTofu>,
    modules: Option<&str>,
) -> anyhow::Result<Vec<u8>> {
    let engine = engine.map(OpenTofu::identity);
    if engine.is_none() && modules.is_none() {
        return Ok(tokio::fs::read(path).await?);
    }
    let bindings = [(MODULE_PLAN_PREFIX, modules), (PLAN_PREFIX, engine)];
    let header_size: usize = bindings
        .iter()
        .filter_map(|(prefix, value)| Some(prefix.len() + value.as_ref()?.len() + 1))
        .sum();
    let mut file = tokio::fs::File::open(path).await?;
    let mut bytes = Vec::with_capacity(header_size + file.metadata().await?.len() as usize);
    for (prefix, value) in bindings {
        if let Some(value) = value {
            bytes.extend_from_slice(prefix);
            bytes.extend_from_slice(value.as_bytes());
            bytes.push(0);
        }
    }
    file.read_to_end(&mut bytes).await?;
    Ok(bytes)
}

pub fn approved_plan<'a>(bytes: &'a [u8], engine: Option<&OpenTofu>) -> anyhow::Result<&'a [u8]> {
    match (bytes.strip_prefix(PLAN_PREFIX), engine) {
        (None, None) => Ok(bytes),
        (Some(data), Some(engine)) => data
            .strip_prefix(engine.identity.as_bytes())
            .and_then(|rest| rest.strip_prefix(&[0]))
            .context("OpenTofu version or digest changed; plan again"),
        _ => anyhow::bail!("OpenTofu selection changed; plan again"),
    }
}

pub fn approved_plan_with_modules<'a>(
    bytes: &'a [u8],
    engine: Option<&OpenTofu>,
    modules: Option<&str>,
) -> anyhow::Result<&'a [u8]> {
    let plan = match (bytes.strip_prefix(MODULE_PLAN_PREFIX), modules) {
        (None, None) => Some(bytes),
        (Some(data), Some(modules)) => data
            .strip_prefix(modules.as_bytes())
            .and_then(|rest| rest.strip_prefix(&[0])),
        _ => None,
    }
    .context("Terraform module mirror selection or pins changed; plan again")?;
    approved_plan(plan, engine)
}

#[cfg(all(test, target_os = "linux"))]
fn sentinel() -> std::os::fd::OwnedFd {
    use rustix::io::{FdFlags, fcntl_dupfd_cloexec, fcntl_setfd};

    // Keep clear of the shell's own low-numbered script and pipe descriptors.
    let fd = fcntl_dupfd_cloexec(File::open("/dev/null").unwrap(), 100).unwrap();
    fcntl_setfd(&fd, FdFlags::empty()).unwrap();
    fd
}

#[cfg(test)]
mod tests {
    use super::*;

    const BINDING: &str = r#"[{"project_id":"00000000-0000-0000-0000-000000000000","environment":"hubspot","version":"1.13.11"}]"#;

    #[tokio::test]
    async fn other_projects_and_environments_keep_the_default_without_a_catalog() {
        let root = tempfile::tempdir().unwrap();
        for (project, env) in [(Uuid::max(), "hubspot"), (Uuid::nil(), "other")] {
            assert!(
                OpenTofu::select(root.path(), Some(BINDING), project, env)
                    .await
                    .unwrap()
                    .is_none()
            );
        }
        for invalid in ["latest", "../tofu", "1.13", "1.2.3-beta", "1.2.3+build"] {
            let bindings = BINDING.replace("1.13.11", invalid);
            for (project, env) in [(Uuid::max(), "hubspot"), (Uuid::nil(), "other")] {
                assert!(
                    OpenTofu::select(root.path(), Some(&bindings), project, env)
                        .await
                        .unwrap()
                        .is_none()
                );
            }
            let err = OpenTofu::select(root.path(), Some(&bindings), Uuid::nil(), "hubspot")
                .await
                .unwrap_err();
            assert!(err.to_string().contains(PROFILE_KEY));
        }
        let malformed = BINDING.replace("\"1.13.11\"", "null");
        assert!(
            OpenTofu::select(root.path(), Some(&malformed), Uuid::max(), "hubspot")
                .await
                .unwrap()
                .is_none()
        );
        assert!(
            OpenTofu::select(root.path(), Some(&malformed), Uuid::nil(), "hubspot")
                .await
                .unwrap_err()
                .to_string()
                .contains("exact version")
        );
        let duplicate = format!(
            "[{},{}]",
            &BINDING[1..BINDING.len() - 1],
            &BINDING[1..BINDING.len() - 1]
        );
        assert!(
            OpenTofu::select(root.path(), Some(&duplicate), Uuid::nil(), "hubspot")
                .await
                .unwrap_err()
                .to_string()
                .contains("duplicate")
        );
    }

    #[cfg(all(target_os = "linux", target_arch = "x86_64"))]
    #[tokio::test]
    async fn missing_and_substituted_releases_never_fall_back_to_path() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let select = || OpenTofu::select(root, Some(BINDING), Uuid::nil(), "hubspot");
        assert!(
            select()
                .await
                .unwrap_err()
                .to_string()
                .contains("not available")
        );
        std::fs::create_dir(root.join("versions")).unwrap();
        let index = root.join("versions/1.13.11");
        std::fs::write(&index, "../other").unwrap();
        assert!(select().await.unwrap_err().to_string().contains("invalid"));
        let digest = "0".repeat(64);
        std::fs::write(index, &digest).unwrap();
        let release = root.join("sha256").join(digest);
        std::fs::create_dir_all(&release).unwrap();
        let missing = select().await.unwrap_err();
        assert_eq!(
            missing.downcast_ref::<io::Error>().unwrap().kind(),
            io::ErrorKind::NotFound
        );
        let other = || OpenTofu::select(root, Some(BINDING), Uuid::max(), "hubspot");
        assert!(other().await.unwrap().is_none());
        std::fs::write(release.join("tofu"), "different binary").unwrap();
        assert!(
            select()
                .await
                .unwrap_err()
                .to_string()
                .contains("SHA-256 mismatch")
        );
        assert!(other().await.unwrap().is_none());
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn version_probe_cannot_inherit_a_worker_descriptor() {
        use std::os::{fd::AsRawFd, unix::fs::PermissionsExt};

        let sentinel = sentinel();
        let script = format!(
            "#!/bin/sh\n[ ! -e /proc/self/fd/{} ] || exit 1\necho 'OpenTofu v1.13.11'\necho 'on linux_amd64'\n",
            sentinel.as_raw_fd()
        );
        let catalog = tempfile::tempdir().unwrap();
        let digest = format!("{:x}", Sha256::digest(script.as_bytes()));
        let release = catalog.path().join("sha256").join(&digest);
        std::fs::create_dir_all(&release).unwrap();
        std::fs::create_dir(catalog.path().join("versions")).unwrap();
        std::fs::write(catalog.path().join("versions/1.13.11"), digest).unwrap();
        let executable = release.join("tofu");
        std::fs::write(&executable, script).unwrap();
        std::fs::set_permissions(&executable, std::fs::Permissions::from_mode(0o700)).unwrap();
        OpenTofu::verify(catalog.path(), Version::new(1, 13, 11)).unwrap();
    }

    #[tokio::test]
    async fn changing_the_digest_or_adding_or_removing_a_pin_requires_a_new_plan() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("plan");
        std::fs::write(&path, b"PK\x03\x04payload").unwrap();
        let mut engine = OpenTofu {
            executable: dir.path().join("tofu"),
            identity: "opentofu-1.13.11 linux_amd64 sha256:aaa".into(),
        };
        let legacy = read_plan(&path, None).await.unwrap();
        let pinned = read_plan(&path, Some(&engine)).await.unwrap();
        assert_eq!(approved_plan(&pinned, Some(&engine)).unwrap(), legacy);
        assert!(approved_plan(&legacy, Some(&engine)).is_err());
        assert!(approved_plan(&pinned, None).is_err());
        engine.identity = engine.identity.replace("1.13.11", "1.12.6");
        assert!(approved_plan(&pinned, Some(&engine)).is_err());
        engine.identity = engine.identity.replace("1.12.6", "1.13.11");
        engine.identity = engine.identity.replace("aaa", "bbb");
        assert!(approved_plan(&pinned, Some(&engine)).is_err());
    }
}
