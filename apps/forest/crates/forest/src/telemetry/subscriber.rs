//! The `tracing` subscriber: the stderr log forest always printed, plus
//! nospan's layer when telemetry is on. Each output has its own filter, so
//! `-v`/`FOREST_LOG` change only what is printed, never what is exported.

use tracing::{Level, Metadata};
use tracing_subscriber::{
    EnvFilter, Layer,
    filter::{FilterExt, LevelFilter, filter_fn},
    layer::SubscriberExt,
    util::SubscriberInitExt,
};

pub fn install(tel: &nospan::Telemetry, verbose: u8) {
    let log = tracing_subscriber::fmt::layer()
        .pretty()
        .with_writer(std::io::stderr)
        .with_filter(log_filter(verbose).and(filter_fn(logged)));
    let registry = tracing_subscriber::registry().with(log);
    let otel = tel
        .layer()
        .map(|layer| layer.with_filter(filter_fn(exported)));
    registry.with(otel).init();
}

fn log_filter(verbose: u8) -> EnvFilter {
    let default = match verbose {
        0 if crate::ui::interactive() => LevelFilter::WARN,
        0 | 1 => LevelFilter::INFO,
        2 => LevelFilter::DEBUG,
        _ => LevelFilter::TRACE,
    };
    EnvFilter::builder()
        .with_default_directive(default.into())
        .with_env_var("FOREST_LOG")
        .from_env_lossy()
        .add_directive("notmad=warn".parse().expect("valid directive"))
}

/// Exported: the spans made for export (target `forest::otel`, fixed and
/// low-cardinality fields only) and forest's WARN/ERROR events as logs,
/// which nospan scrubs. The `#[instrument]` spans record arguments such as
/// paths and config keys, so they stay local.
fn exported(meta: &Metadata<'_>) -> bool {
    is_exported(meta.target(), meta.is_span(), *meta.level())
}

fn logged(meta: &Metadata<'_>) -> bool {
    !(meta.is_span() && meta.target() == super::TARGET)
}

pub(super) fn is_exported(target: &str, is_span: bool, level: Level) -> bool {
    if is_span {
        return target == super::TARGET;
    }
    target.starts_with("forest") && level <= Level::WARN
}
