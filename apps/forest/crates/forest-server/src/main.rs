use opentelemetry::{global, trace::TracerProvider as _};
use opentelemetry_appender_tracing::layer::OpenTelemetryTracingBridge;
use opentelemetry_sdk::{
    logs::SdkLoggerProvider, metrics::SdkMeterProvider, trace::SdkTracerProvider,
};
use tracing_subscriber::{EnvFilter, prelude::*};

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    forest_server::tls::install_crypto_provider();

    dotenvy::dotenv().ok();
    let otel = if std::env::var("OTEL_SERVICE_NAME").is_ok() {
        Some(Otlp::init()?)
    } else {
        init_stdout()?;
        None
    };

    forest_server::cli::execute(otel.as_ref().map(|otel| otel.metrics.clone())).await
}

struct Otlp {
    logs: SdkLoggerProvider,
    metrics: SdkMeterProvider,
    traces: SdkTracerProvider,
}

impl Otlp {
    fn init() -> anyhow::Result<Self> {
        let logs = canopy_otel::init_logs();
        let metrics = canopy_otel::init_metrics();
        let traces = canopy_otel::init_traces();
        let filter = EnvFilter::from_default_env()
            .add_directive("notmad=debug".parse()?)
            .add_directive("nodrift=debug".parse()?);
        let log_filter = EnvFilter::from_default_env()
            .add_directive("notmad=debug".parse()?)
            .add_directive("nodrift=debug".parse()?)
            .add_directive("hyper=off".parse()?)
            .add_directive("tonic=off".parse()?)
            .add_directive("h2=off".parse()?)
            .add_directive("reqwest=off".parse()?)
            .add_directive("opentelemetry=off".parse()?)
            .add_directive("Pyroscope=off".parse()?);
        tracing_subscriber::registry()
            .with(filter)
            .with(OpenTelemetryTracingBridge::new(&logs).with_filter(log_filter))
            .with(tracing_subscriber::fmt::layer().with_thread_names(true))
            .with(
                tracing_opentelemetry::layer()
                    .with_tracer(traces.tracer("tracing-otel-subscriber")),
            )
            .with(tracing_opentelemetry::MetricsLayer::new(metrics.clone()))
            .try_init()?;
        global::set_meter_provider(metrics.clone());
        global::set_tracer_provider(traces.clone());
        Ok(Self {
            logs,
            metrics,
            traces,
        })
    }
}

impl Drop for Otlp {
    fn drop(&mut self) {
        if canopy_otel::shutdown(&self.traces, &self.metrics, &self.logs).is_err() {
            eprintln!("failed to flush OpenTelemetry on shutdown");
        }
    }
}

fn init_stdout() -> anyhow::Result<()> {
    let log_level = std::env::var("LOG_LEVEL");

    match log_level.as_ref().map(|r| r.as_str()) {
        Ok("json") => {
            tracing_subscriber::fmt()
                .json()
                .with_env_filter(
                    EnvFilter::from_default_env().add_directive("notmad=trace".parse()?),
                )
                .init();
        }
        Ok("short") => {
            tracing_subscriber::fmt()
                .with_line_number(false)
                .with_target(false)
                .with_file(false)
                .with_level(true)
                .with_env_filter(
                    EnvFilter::from_default_env().add_directive("notmad=trace".parse()?),
                )
                .init();
        }
        _ => {
            tracing_subscriber::fmt()
                .pretty()
                .with_env_filter(
                    EnvFilter::from_default_env().add_directive("notmad=trace".parse()?),
                )
                .init();
        }
    }

    Ok(())
}
