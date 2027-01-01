#![allow(dead_code, clippy::too_many_arguments)]

mod cli;
mod download;
mod grpc;
mod services;
mod state;

mod component_registry;

mod component_cache;
mod requirements;
mod user_config;
mod user_locations;
mod user_state;

mod contexts;
mod contracts;
mod diagnostics;
mod features;
mod global;
mod lockfile;
mod models;
mod project_artifacts;
mod version_spec;

mod telemetry;
mod tools;

mod forest_context;
mod ui;

fn main() -> std::process::ExitCode {
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .expect("Failed building the Runtime");

    let _ = rustls::crypto::ring::default_provider().install_default();

    dotenvy::dotenv().ok();

    let tel = telemetry::init();
    let cli = match cli::parse(&tel) {
        Ok(cli) => cli,
        Err(code) => return code,
    };
    telemetry::install_subscriber(&tel, cli.verbose());

    let result = runtime.block_on(cli::execute(cli));
    if let Err(err) = &result {
        eprintln!("{err:?}");
    }
    drop(runtime);

    telemetry::finish(tel, &result)
}
