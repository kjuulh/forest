use std::time::Duration;

use async_trait::async_trait;
use tokio::sync::watch;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Admission {
    Accepting,
    Paused(String),
}

#[async_trait]
pub trait Lifecycle: Send + Sync {
    /// `true` before every claim proceeds, `false` once nothing is held.
    /// Calls are never concurrent. An error on `true` refuses the claim.
    async fn on_busy(&self, busy: bool) -> anyhow::Result<()>;

    /// Checked after `on_busy(true)`, so a stop the platform decided before
    /// the busy signal landed still refuses the claim. An error refuses it.
    async fn is_stopping(&self) -> anyhow::Result<bool>;

    /// Paused may return to Accepting, and claiming then resumes.
    fn admission(&self) -> watch::Receiver<Admission>;

    /// How long the platform waits between SIGTERM and SIGKILL, when it caps
    /// that below the configured drain. `None` means the drain is trusted.
    fn stop_budget(&self) -> Option<Duration> {
        None
    }
}

pub struct NoLifecycle {
    admission: watch::Sender<Admission>,
}

impl Default for NoLifecycle {
    fn default() -> Self {
        Self {
            admission: watch::Sender::new(Admission::Accepting),
        }
    }
}

#[async_trait]
impl Lifecycle for NoLifecycle {
    async fn on_busy(&self, _busy: bool) -> anyhow::Result<()> {
        Ok(())
    }

    async fn is_stopping(&self) -> anyhow::Result<bool> {
        Ok(false)
    }

    fn admission(&self) -> watch::Receiver<Admission> {
        self.admission.subscribe()
    }
}
