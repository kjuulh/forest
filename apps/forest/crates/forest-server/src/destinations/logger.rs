use std::time::UNIX_EPOCH;

use tokio::sync::mpsc::UnboundedSender;

use crate::secret_refs::Masks;
use crate::services::{
    release_logs_registry::{LogChannel, LogLine, ReleaseLogsRegistry},
    release_registry::ReleaseItem,
};

#[derive(Clone)]
pub struct DestinationLogger {
    input: UnboundedSender<(LogChannel, String, bool)>,
    masks: Masks,
}

impl DestinationLogger {
    pub fn new(release: ReleaseItem, registry: ReleaseLogsRegistry) -> Self {
        let (input, mut output) =
            tokio::sync::mpsc::unbounded_channel::<(LogChannel, String, bool)>();

        let _release = release.clone();
        let _handle = tokio::spawn(async move {
            let attempt = uuid::Uuid::now_v7();
            let release = _release.clone();

            let max_size = 1024 * 1000;

            let mut buffer: Vec<LogLine> = Vec::new();
            let mut current_size = 0;
            let mut sequence: i64 = 0;
            let mut interval = tokio::time::interval(std::time::Duration::from_secs(1));
            interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);

            tracing::debug!(
                release_intent_id = %release.release_intent_id,
                destination_id = %release.destination_id,
                "destination logger started"
            );

            loop {
                let msg = tokio::select! {
                    _ = interval.tick() => {
                        if current_size != 0 {
                            if let Err(e) = registry.insert_log_block(
                                attempt,
                                release.release_intent_id,
                                release.destination_id,
                                &buffer,
                                sequence,
                            ).await {
                                tracing::error!("failed to commit log block: {:?}", e);
                            } else {
                                tracing::debug!(
                                    release_intent_id = %release.release_intent_id,
                                    sequence = sequence,
                                    lines = buffer.len(),
                                    "logger: committed log block"
                                );
                                buffer.clear();
                                current_size = 0;
                                sequence += 1;
                            }
                        }
                        continue;
                    }
                    msg = output.recv() => {
                       msg
                    }
                };

                match msg {
                    Some((channel, line, native)) => {
                        current_size += channel.size() + line.len();

                        if current_size > max_size {
                            if let Err(e) = registry
                                .insert_log_block(
                                    attempt,
                                    release.release_intent_id,
                                    release.destination_id,
                                    &buffer,
                                    sequence,
                                )
                                .await
                            {
                                tracing::error!("failed to commit log block: {:?}", e);
                            } else {
                                buffer.clear();
                                current_size = 0;
                                sequence += 1;
                            }
                        }

                        buffer.push(LogLine {
                            channel,
                            line,
                            native,
                            timestamp: std::time::SystemTime::now()
                                .duration_since(UNIX_EPOCH)
                                .expect("to be able to get system time")
                                .as_millis(),
                        });
                    }
                    None => {
                        tracing::trace!("exiting destination logger");
                        if current_size != 0
                            && let Err(e) = registry
                                .insert_log_block(
                                    attempt,
                                    release.release_intent_id,
                                    release.destination_id,
                                    &buffer,
                                    sequence,
                                )
                                .await
                        {
                            tracing::error!("failed to commit log block: {:?}", e);
                        }
                        return;
                    }
                }
            }
        });

        Self {
            input,
            masks: Masks::default(),
        }
    }

    pub fn detached() -> Self {
        let (input, mut output) =
            tokio::sync::mpsc::unbounded_channel::<(LogChannel, String, bool)>();
        tokio::spawn(async move { while output.recv().await.is_some() {} });
        Self {
            input,
            masks: Masks::default(),
        }
    }

    #[cfg(test)]
    pub(crate) fn for_test() -> (
        Self,
        tokio::sync::mpsc::UnboundedReceiver<(LogChannel, String, bool)>,
    ) {
        let (input, output) = tokio::sync::mpsc::unbounded_channel();
        (
            Self {
                input,
                masks: Masks::default(),
            },
            output,
        )
    }

    pub fn with_masks(mut self, masks: Masks) -> Self {
        self.masks = masks;
        self
    }

    pub fn mask(&self, text: &str) -> String {
        self.masks.apply(text)
    }

    pub(crate) fn masks(&self) -> &Masks {
        &self.masks
    }

    pub(crate) fn log_native(&self, channel: LogChannel, line: String) {
        self.send(channel, line, true);
    }

    fn send(&self, channel: LogChannel, line: String, native: bool) {
        if self.input.send((channel, line, native)).is_err() {
            tracing::warn!("failed to send log line");
        }
    }

    pub fn log_stdout(&self, line: &str) {
        self.log(LogChannel::Stdout, line);
    }

    pub fn log_stderr(&self, line: &str) {
        self.log(LogChannel::Stderr, line);
    }

    fn log(&self, channel: LogChannel, line: &str) {
        self.send(channel, self.masks.apply(line), false);
    }
}
