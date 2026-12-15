use std::time::Duration;

use tokio_util::sync::CancellationToken;

use super::OutboxRelay;

impl OutboxRelay {
    /// Samples the backlog and drains every `every`, until cancelled. This alone is correct;
    /// notifications only make it sooner. A backed-off stream becomes due with time, and only a
    /// sweep notices that.
    pub async fn sweep(&self, every: Duration, cancel: CancellationToken) {
        let mut interval = tokio::time::interval(every);
        interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            tokio::select! {
                _ = cancel.cancelled() => return,
                _ = interval.tick() => {
                    if let Err(error) = self.record_backlog().await {
                        tracing::warn!(error = %format!("{error:#}"), "outbox backlog unavailable");
                    }
                    self.drain_logged().await;
                }
            }
        }
    }
}
