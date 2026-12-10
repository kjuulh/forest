use std::time::Duration;

use notmad::{Component, ComponentInfo, MadError};
use tokio_util::sync::CancellationToken;

use super::SecretStore;

/// Re-seals every organisation secret whose data key is older than
/// `max_age`. Each re-seal draws a fresh data key and wraps it with the
/// current key provider, so it also moves the secret onto the newest KMS key
/// material.
pub struct SecretRotator {
    store: SecretStore,
    max_age: Duration,
    interval: Duration,
}

impl SecretRotator {
    pub fn new(store: SecretStore, max_age: Duration) -> Self {
        Self {
            store,
            max_age,
            interval: Duration::from_secs(60 * 60),
        }
    }

    async fn rotate_due(&self) -> anyhow::Result<usize> {
        let cutoff = chrono::Utc::now() - chrono::Duration::from_std(self.max_age)?;
        Ok(self.store.reseal_sealed_before(cutoff).await?)
    }
}

impl Component for SecretRotator {
    fn info(&self) -> ComponentInfo {
        "forest-server/secret-rotator".into()
    }

    async fn run(&self, cancellation_token: CancellationToken) -> Result<(), MadError> {
        let mut interval = tokio::time::interval(self.interval);
        interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);

        loop {
            tokio::select! {
                _ = cancellation_token.cancelled() => break,
                _ = interval.tick() => match self.rotate_due().await {
                    Ok(0) => {}
                    Ok(n) => tracing::info!(resealed = n, "re-sealed secrets under fresh data keys"),
                    Err(e) => tracing::error!("secret rotation failed: {e:#}"),
                },
            }
        }

        Ok(())
    }
}
