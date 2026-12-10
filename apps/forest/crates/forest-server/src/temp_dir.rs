use std::{
    env::temp_dir,
    ops::Deref,
    path::{Path, PathBuf},
    sync::Arc,
    time::SystemTime,
};

use anyhow::Context;
use notmad::{Component, ComponentInfo, MadError};
use rand::RngExt;
use tokio_util::{sync::CancellationToken, task::TaskTracker};

use crate::state::State;

#[derive(Clone)]
pub struct TempDirectories {
    cleanup: TaskTracker,
}

impl TempDirectories {
    pub async fn create_emphemeral_temp(&self) -> anyhow::Result<GuardedTempDirectory> {
        let temp = self.create_temp().await?;

        Ok(GuardedTempDirectory::new(self.cleanup.clone(), temp))
    }

    pub fn inherit_temp(&self, path: &Path) -> TempDirectory {
        TempDirectory::Inherited {
            path: path.to_path_buf(),
        }
    }

    pub async fn create_temp(&self) -> anyhow::Result<TempDirectory> {
        self.garbage_collect().await.context("garbage collect")?;

        let random_path = self.base_dir().join(generate_id(10));

        tokio::fs::create_dir_all(&random_path)
            .await
            .context("create temp parent dir")?;

        Ok(TempDirectory::Owned {
            last_modified: SystemTime::now(),
            path: random_path,
        })
    }

    pub async fn index(&self) -> anyhow::Result<Index> {
        let base = self.base_dir();

        if !base.exists() {
            return Ok(Index::default());
        }

        let mut directories = Index::default();

        let mut entries = tokio::fs::read_dir(base).await?;
        while let Some(entry) = entries.next_entry().await? {
            let metadata = match entry.metadata().await {
                Ok(m) => m,
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
                Err(e) => return Err(e.into()),
            };
            let path = entry.path();

            directories.add(path, metadata.modified()?);
        }

        Ok(directories)
    }

    pub async fn garbage_collect(&self) -> anyhow::Result<()> {
        let index = self.index().await?;

        if index.size_expired() == 0 {
            return Ok(());
        }

        tracing::info!(
            garbage_count = index.size_expired(),
            "collecting tempdirs for deletion"
        );

        let workers = noworkers::Workers::new();
        for directory in index.directories.iter().filter(|d| d.is_expired()) {
            let directory = directory.clone();
            workers
                .add(move |_| async move {
                    tracing::debug!("removing temp dir: {}", directory.to_string());
                    directory.remove().await?;

                    Ok::<(), anyhow::Error>(())
                })
                .await?;
        }

        workers.wait().await?;

        Ok(())
    }

    fn base_dir(&self) -> PathBuf {
        temp_dir().join("forest").join("tmp")
    }
}

pub trait TempDirectoriesState {
    fn temp_directories(&self) -> TempDirectories;
}

impl TempDirectoriesState for State {
    fn temp_directories(&self) -> TempDirectories {
        TempDirectories {
            cleanup: self.temp_cleanup.clone(),
        }
    }
}

#[derive(Clone, Debug)]
pub enum TempDirectory {
    Owned {
        last_modified: SystemTime,
        path: PathBuf,
    },
    Inherited {
        path: PathBuf,
    },
}

impl Deref for TempDirectory {
    type Target = PathBuf;

    fn deref(&self) -> &Self::Target {
        match self {
            TempDirectory::Owned { path, .. } => path,
            TempDirectory::Inherited { path } => path,
        }
    }
}

impl TempDirectory {
    #[allow(clippy::inherent_to_string)]
    pub fn to_string(&self) -> String {
        self.path().display().to_string()
    }

    pub fn is_expired(&self) -> bool {
        match self {
            TempDirectory::Owned { last_modified, .. } => {
                let modified = last_modified
                    .duration_since(std::time::UNIX_EPOCH)
                    .unwrap_or_default()
                    .as_secs();

                let now = std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .unwrap_or_default()
                    .as_secs();

                const SECONDS_7_DAYS: u64 = 60 * 60 * 24 * 7;

                modified < now - SECONDS_7_DAYS
            }
            TempDirectory::Inherited { .. } => false,
        }
    }

    async fn remove(&self) -> anyhow::Result<()> {
        match tokio::fs::remove_dir_all(self.path()).await {
            Ok(()) => Ok(()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                tracing::debug!(path = %self.path().display(), "temp dir already removed");
                Ok(())
            }
            Err(e) => Err(e.into()),
        }
    }

    fn path(&self) -> &Path {
        match self {
            TempDirectory::Owned { path, .. } => path,
            TempDirectory::Inherited { path } => path,
        }
    }
}

#[derive(Clone, Debug, Default)]
pub struct Index {
    directories: Vec<TempDirectory>,
}

impl Index {
    fn add(&mut self, path: PathBuf, modified: SystemTime) {
        self.directories.push(TempDirectory::Owned {
            path,
            last_modified: modified,
        })
    }

    fn size_expired(&self) -> usize {
        self.directories.iter().filter(|d| d.is_expired()).count()
    }
}

pub struct GuardedTempDirectory {
    inner: Arc<InnerGuardedTempDirectory>,
}
impl GuardedTempDirectory {
    fn new(cleanup: TaskTracker, temp: TempDirectory) -> Self {
        Self {
            inner: Arc::new(InnerGuardedTempDirectory { cleanup, temp }),
        }
    }
}
impl Deref for GuardedTempDirectory {
    type Target = PathBuf;
    fn deref(&self) -> &Self::Target {
        match &self.inner.temp {
            TempDirectory::Owned { path, .. } => path,
            TempDirectory::Inherited { path } => path,
        }
    }
}

struct InnerGuardedTempDirectory {
    cleanup: TaskTracker,
    temp: TempDirectory,
}

impl Drop for InnerGuardedTempDirectory {
    fn drop(&mut self) {
        let temp = self.temp.clone();
        let Ok(runtime) = tokio::runtime::Handle::try_current() else {
            if let Err(e) = std::fs::remove_dir_all(temp.path())
                && e.kind() != std::io::ErrorKind::NotFound
            {
                tracing::warn!(path = %temp.to_string(), "failed to remove temp dir: {e}");
            }
            return;
        };
        self.cleanup.spawn_on(
            async move {
                if let Err(e) = temp.remove().await {
                    tracing::warn!(path = %temp.to_string(), "failed to remove temp dir: {e:#}");
                }
            },
            &runtime,
        );
    }
}

/// Waits, after the release drain, for the temp directories dropped so far
/// to be removed; they can hold plans and rendered secret variables.
/// `garbage_collect` removes what a killed process leaves behind.
pub struct TempDirCleanup {
    cleanup: TaskTracker,
}

impl TempDirCleanup {
    pub fn new(cleanup: TaskTracker) -> Self {
        Self { cleanup }
    }
}

impl Component for TempDirCleanup {
    fn info(&self) -> ComponentInfo {
        "forest-server/temp-dir-cleanup".into()
    }

    async fn run(&self, cancellation_token: CancellationToken) -> Result<(), MadError> {
        cancellation_token.cancelled().await;
        self.cleanup.close();
        self.cleanup.wait().await;
        Ok(())
    }
}

const ALPHABET: &[u8] = b"abcdefghijklmnopqrstuvwxyz0123456789-_";

fn generate_id(len: usize) -> String {
    let mut rng = rand::rng();
    (0..len)
        .map(|_| {
            let idx = rng.random_range(0..ALPHABET.len());
            ALPHABET[idx] as char
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_directories() -> (TempDirectories, TaskTracker) {
        let cleanup = TaskTracker::new();
        (
            TempDirectories {
                cleanup: cleanup.clone(),
            },
            cleanup,
        )
    }

    #[tokio::test]
    async fn a_guarded_temp_dir_is_removed_once_dropped() {
        let (temp, cleanup) = temp_directories();
        let dir = temp.create_emphemeral_temp().await.unwrap();
        let path = dir.to_path_buf();
        tokio::fs::write(path.join("plan"), "secret").await.unwrap();
        assert!(path.exists());

        drop(dir);
        cleanup.close();
        cleanup.wait().await;
        assert!(!path.exists());
    }

    #[tokio::test]
    async fn shutdown_waits_for_dropped_temp_dirs_to_be_removed() {
        let (temp, cleanup) = temp_directories();
        let component = TempDirCleanup::new(cleanup);
        let shutdown = CancellationToken::new();
        let dir = temp.create_emphemeral_temp().await.unwrap();
        let path = dir.to_path_buf();
        tokio::fs::write(path.join("plan"), "secret").await.unwrap();

        drop(dir);
        assert!(path.exists(), "removal runs in the background");
        shutdown.cancel();
        component.run(shutdown).await.unwrap();
        assert!(!path.exists(), "removed before the server exits");
    }

    #[test]
    fn a_guarded_temp_dir_dropped_outside_a_runtime_is_removed_at_once() {
        let runtime = tokio::runtime::Runtime::new().unwrap();
        let (temp, _cleanup) = temp_directories();
        let dir = runtime.block_on(temp.create_emphemeral_temp()).unwrap();
        let path = dir.to_path_buf();
        drop(runtime);

        drop(dir);
        assert!(!path.exists());
    }
}
