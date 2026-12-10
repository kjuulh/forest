use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use forest_grpc_interface::PushLogRequest;
use tokio::sync::mpsc;

#[derive(Clone)]
pub struct RemoteLogger {
    release_token: String,
    sender: mpsc::UnboundedSender<PushLogRequest>,
    masks: Masks,
}

#[derive(Clone, Default)]
pub struct Masks(Arc<Vec<String>>);

const MIN_MASKED_LINE: usize = 4;

impl Masks {
    pub fn new<'a>(values: impl IntoIterator<Item = &'a str>) -> Self {
        let mut masks = Vec::new();
        for value in values.into_iter().filter(|v| !v.is_empty()) {
            if value.contains('\n') {
                masks.extend(
                    value
                        .lines()
                        .map(str::trim)
                        .filter(|l| l.len() >= MIN_MASKED_LINE)
                        .map(str::to_string),
                );
            }
            masks.push(value.to_string());
        }
        masks.sort_by_key(|m| std::cmp::Reverse(m.len()));
        masks.dedup();
        Self(Arc::new(masks))
    }

    pub fn apply(&self, text: &str) -> String {
        let mut out = text.to_string();
        for mask in self.0.iter() {
            if out.contains(mask.as_str()) {
                out = out.replace(mask.as_str(), "***");
            }
        }
        out
    }
}

impl RemoteLogger {
    pub fn new(release_token: String, sender: mpsc::UnboundedSender<PushLogRequest>) -> Self {
        Self {
            release_token,
            sender,
            masks: Masks::default(),
        }
    }

    pub fn with_masks(mut self, masks: Masks) -> Self {
        self.masks = masks;
        self
    }

    pub fn log_stdout(&self, line: &str) {
        self.send("stdout", line);
    }

    pub fn log_stderr(&self, line: &str) {
        self.send("stderr", line);
    }

    fn send(&self, channel: &str, line: &str) {
        let timestamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_millis() as u64;

        let _ = self.sender.send(PushLogRequest {
            release_token: self.release_token.clone(),
            channel: channel.to_string(),
            line: self.masks.apply(line),
            timestamp,
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_masked_value_never_reaches_the_log_stream() {
        let (tx, mut rx) = mpsc::unbounded_channel();
        let logger = RemoteLogger::new("t".into(), tx).with_masks(Masks::new(["s3cr3t-token"]));
        logger.log_stdout("using s3cr3t-token now");
        assert_eq!(rx.try_recv().unwrap().line, "using *** now");
    }

    #[test]
    fn each_line_of_a_multi_line_value_is_masked() {
        let masks = Masks::new(["-----BEGIN-----\nAAAABBBB\n-----END-----"]);
        assert_eq!(masks.apply("x AAAABBBB"), "x ***");
    }

    #[test]
    fn no_masks_leave_lines_alone() {
        assert_eq!(Masks::default().apply("plain"), "plain");
    }
}
