use std::{sync::Arc, time::Duration};

use async_trait::async_trait;
use sha2::{Digest, Sha256};

pub fn wake_subject(external_host: &str) -> String {
    format!(
        "forest.projection.settings.{:x}.changed",
        Sha256::digest(external_host.as_bytes())
    )
}

/// A best-effort nudge after a committed settings change. Replicas poll anyway, so a lost wake
/// only delays convergence.
#[async_trait]
pub trait SettingsWakePort: Send + Sync {
    async fn wake(&self);
}

#[derive(Clone)]
pub struct SettingsWake(Arc<dyn SettingsWakePort>);

impl SettingsWake {
    pub fn new(port: impl SettingsWakePort + 'static) -> Self {
        Self(Arc::new(port))
    }

    pub async fn wake(&self) {
        self.0.wake().await
    }
}

pub struct NatsSettingsWake {
    nats: async_nats::Client,
    subject: async_nats::Subject,
}

impl NatsSettingsWake {
    pub fn new(nats: async_nats::Client, external_host: &str) -> Self {
        Self {
            nats,
            subject: wake_subject(external_host).into(),
        }
    }
}

#[async_trait]
impl SettingsWakePort for NatsSettingsWake {
    async fn wake(&self) {
        let wake = self.nats.publish(self.subject.clone(), Default::default());
        match tokio::time::timeout(Duration::from_millis(100), wake).await {
            Ok(Ok(())) => {}
            Ok(Err(error)) => {
                tracing::debug!(%error, "projection settings wake failed; replicas will poll");
            }
            Err(_) => tracing::debug!("projection settings wake timed out; replicas will poll"),
        }
    }
}
