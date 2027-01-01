//! OpenTelemetry for the forest CLI, through nospan.
//!
//! Inert unless an OTLP destination is set (`OTEL_EXPORTER_OTLP_ENDPOINT` or
//! `OTEL_EXPORTER_OTLP_TRACES_ENDPOINT`): no exporter, thread or network.
//! Each invocation is one span named after the command path; `tracing`
//! spans at INFO and above become its children (see `subscriber`). What is
//! recorded is documented in `docs/docs/reference/telemetry.md`.

mod process;
mod rpc;
mod rpc_body;
mod subscriber;

pub use process::{process_span, record_exit, std_command, tokio_command};
pub use rpc::RpcSpan;
pub use rpc_body::RpcBody;
pub use subscriber::install as install_subscriber;

/// The target of every span made for export. Only these spans are
/// exported, and the stderr log never shows them, so its output is the
/// same with telemetry on or off.
const TARGET: &str = "forest::otel";

/// Flags whose values are recorded: low-cardinality and never secret.
/// Every other flag is recorded by name only.
const ALLOWED_FLAGS: &[&str] = &["format", "environment", "download-concurrency"];

/// Starts telemetry for this invocation from the process environment.
pub fn init() -> nospan::Telemetry {
    let config = ALLOWED_FLAGS.iter().fold(
        nospan::Config::new("forest", env!("CARGO_PKG_VERSION")),
        |config, flag| config.allow_flag(flag),
    );
    nospan::init(config)
}

/// Ends the invocation: records a scrubbed error, flushes within the export
/// deadline and returns the exit code for `main`.
pub fn finish(tel: nospan::Telemetry, result: &anyhow::Result<()>) -> std::process::ExitCode {
    match result {
        Ok(()) => tel.finish(0),
        Err(err) => {
            tel.fail(format!("{err:#}"));
            tel.finish(1)
        }
    }
}

#[cfg(test)]
mod tests;
