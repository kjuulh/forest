//! A release's stored log blocks as WaitRelease shows them: per attempt, with
//! Terraform root output values hidden on stdout (#577).

use std::collections::HashMap;

use forest_grpc_interface::ReleaseLogLine;
use uuid::Uuid;

use crate::destinations::terraform_output_values::OutputValues;
use crate::services::release_logs_registry::{LogBlock, LogChannel, LogLine};

#[cfg(test)]
#[path = "release_log_lines_tests.rs"]
mod tests;

#[derive(Debug, Default)]
pub(super) struct AttemptLogs(HashMap<Uuid, OutputValues>);

impl AttemptLogs {
    pub(super) fn shown(&mut self, block: LogBlock, destination: &str) -> Vec<ReleaseLogLine> {
        let values = self.0.entry(block.release_attempt).or_default();
        let mut shown = Vec::with_capacity(block.log_lines.len());
        for log_line in block.log_lines {
            if log_line.channel == LogChannel::Stderr {
                shown.push(release_log_line(
                    destination,
                    &log_line,
                    log_line.line.clone(),
                ));
                continue;
            }
            shown.extend(
                values
                    .line(&log_line.line)
                    .map(|line| release_log_line(destination, &log_line, line.into_owned())),
            );
        }
        shown
    }
}

fn release_log_line(destination: &str, stored: &LogLine, line: String) -> ReleaseLogLine {
    let channel = match stored.channel {
        LogChannel::Stdout => forest_grpc_interface::LogChannel::Stdout,
        LogChannel::Stderr => forest_grpc_interface::LogChannel::Stderr,
    };
    ReleaseLogLine {
        destination: destination.to_string(),
        line,
        timestamp: stored.timestamp.to_string(),
        channel: channel.into(),
    }
}
