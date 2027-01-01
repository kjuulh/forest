//! Child processes: every command forest starts gets `TRACEPARENT` for the
//! current span, so instrumented tools (components, nested forest runs)
//! join the trace as children. Without telemetry the environment is
//! untouched, so an inherited `TRACEPARENT` still reaches the child.

use std::{ffi::OsStr, process::ExitStatus};

use tracing::{Span, field::Empty};

/// `tokio::process::Command::new`, joined to the current span.
pub fn tokio_command(program: impl AsRef<OsStr>) -> tokio::process::Command {
    let mut cmd = tokio::process::Command::new(program);
    nospan::propagate(cmd.as_std_mut());
    cmd
}

/// `std::process::Command::new`, joined to the current span.
pub fn std_command(program: impl AsRef<OsStr>) -> std::process::Command {
    let mut cmd = std::process::Command::new(program);
    nospan::propagate(&mut cmd);
    cmd
}

/// A CLIENT span for one child process. `name` is a fixed label chosen in
/// code (`cue`, `bash`, `component`), never a path or argument.
pub fn process_span(name: &'static str) -> Span {
    tracing::info_span!(
        target: super::TARGET,
        "process",
        otel.name = name,
        otel.kind = "client",
        otel.status_code = Empty,
        process.executable.name = name,
        process.exit.code = Empty,
        error.type = Empty,
    )
}

/// Records how the child in the current span ended.
pub fn record_exit(status: &ExitStatus) {
    let span = Span::current();
    match status.code() {
        Some(0) => {
            span.record("process.exit.code", 0);
        }
        Some(code) => {
            span.record("process.exit.code", code);
            span.record("error.type", format!("exit_{code}"));
            span.record("otel.status_code", "ERROR");
        }
        None => {
            span.record("error.type", signal_label(status));
            span.record("otel.status_code", "ERROR");
        }
    }
}

#[cfg(unix)]
fn signal_label(status: &ExitStatus) -> String {
    use std::os::unix::process::ExitStatusExt;
    status
        .signal()
        .map_or_else(|| "unknown".to_owned(), |n| format!("signal_{n}"))
}

#[cfg(not(unix))]
fn signal_label(_: &ExitStatus) -> String {
    "unknown".to_owned()
}
