//! Hides the values of Terraform root outputs in plan output and release logs.
//!
//! OpenTofu prints every root output not declared sensitive, in a plan's
//! "Changes to Outputs" and again after an apply. An output that holds a
//! credential would show on the release page, so only each output's name and
//! whether it changes are kept. Ported from upstream Forest #577.

use std::{borrow::Cow, sync::Arc};

use tokio::io::{AsyncBufReadExt, AsyncRead, BufReader};
use tokio::sync::Mutex;

use super::logger::DestinationLogger;
use super::terraform_output_lines::{Line, change, opened, output};

#[cfg(test)]
#[path = "terraform_output_stream_tests.rs"]
mod stream_tests;
#[cfg(test)]
#[path = "terraform_output_values_tests.rs"]
mod tests;

/// Feed one command's output, or one stored log attempt, a line at a time.
#[derive(Debug, Default)]
pub struct OutputValues {
    section: Section,
    blank: bool,
    dropped: bool,
}

#[derive(Debug, Default)]
enum Section {
    #[default]
    Text,
    Changes,
    Outputs {
        heredoc: Option<String>,
    },
}

impl OutputValues {
    /// Nothing is yielded for a line that was part of a value.
    pub fn line<'a>(&mut self, line: &'a str) -> impl Iterator<Item = Cow<'a, str>> + use<'a> {
        let read = self.read(line);
        let (blank, shown) = self.show(read, line);
        [blank.then_some(Cow::Borrowed("")), shown]
            .into_iter()
            .flatten()
    }

    fn read<'a>(&mut self, line: &'a str) -> Line<'a> {
        match &mut self.section {
            Section::Text => Line::End,
            Section::Changes => change(line),
            Section::Outputs {
                heredoc: heredoc @ Some(_),
            } => {
                if heredoc.as_deref() == Some(line) {
                    *heredoc = None;
                }
                Line::Dropped
            }
            Section::Outputs { heredoc } => {
                let read = output(line);
                if matches!(read, Line::Entry(_) | Line::Dropped) {
                    *heredoc = opened(line);
                }
                read
            }
        }
    }

    fn show<'a>(&mut self, read: Line<'a>, line: &'a str) -> (bool, Option<Cow<'a, str>>) {
        let (blank, shown) = match read {
            Line::Blank => {
                self.blank = true;
                return (false, None);
            }
            Line::Dropped => {
                self.dropped = true;
                return (false, None);
            }
            Line::Entry(entry) => (self.blank && !self.dropped, entry),
            Line::End => {
                self.section = Section::after(line);
                (self.blank, Cow::Borrowed(line))
            }
        };
        self.blank = false;
        self.dropped = false;
        (blank, Some(shown))
    }
}

impl Section {
    fn after(line: &str) -> Self {
        match line {
            "Changes to Outputs:" => Section::Changes,
            "Outputs:" => Section::Outputs { heredoc: None },
            _ => Section::Text,
        }
    }
}

/// The whole of a stored plan output or log, with output values hidden.
pub fn hide(text: &str) -> String {
    let mut values = OutputValues::default();
    let mut shown = String::with_capacity(text.len());
    for line in text.lines().flat_map(|line| values.line(line)) {
        shown.push_str(&line);
        shown.push('\n');
    }
    if !text.ends_with('\n') {
        shown.pop();
    }
    shown
}

/// Logs a Terraform command's stdout with output values hidden, and appends
/// each shown line, masked, to `captured` when given.
pub async fn log_stdout(
    stdout: impl AsyncRead + Unpin,
    logger: DestinationLogger,
    captured: Option<Arc<Mutex<String>>>,
) {
    let mut lines = BufReader::new(stdout).lines();
    let mut outputs = OutputValues::default();
    while let Ok(Some(line)) = lines.next_line().await {
        for line in outputs.line(&line) {
            tracing::debug!("terraform@1: {}", logger.mask(&line));
            logger.log_stdout(&line);
            if let Some(captured) = &captured {
                let mut buf = captured.lock().await;
                if !buf.is_empty() {
                    buf.push('\n');
                }
                buf.push_str(&logger.mask(&line));
            }
        }
    }
}
