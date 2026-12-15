use std::time::Duration;

use tokio_util::sync::CancellationToken;

use super::OutboxRelay;

const RECONNECT_AFTER: Duration = Duration::from_secs(5);

impl OutboxRelay {
    /// Drains whenever a staging transaction commits, until cancelled. Notifications are lost
    /// while the listener reconnects, so [`OutboxRelay::sweep`] must run beside it.
    pub async fn follow(&self, cancel: CancellationToken) {
        while !cancel.is_cancelled() {
            let mut listener = match self.outbox.listen().await {
                Ok(listener) => listener,
                Err(error) => {
                    tracing::warn!(%error, "outbox listener unavailable");
                    tokio::select! {
                        _ = cancel.cancelled() => return,
                        _ = tokio::time::sleep(RECONNECT_AFTER) => continue,
                    }
                }
            };
            loop {
                tokio::select! {
                    _ = cancel.cancelled() => return,
                    notified = listener.recv() => {
                        if let Err(error) = notified {
                            tracing::warn!(%error, "outbox listener dropped");
                            break;
                        }
                    }
                }
                self.drain_logged().await;
            }
        }
    }
}
