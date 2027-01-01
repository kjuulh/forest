use tracing::Level;

use super::{process, rpc::split_path, rpc_body::grpc_status, subscriber::is_exported};

#[test]
fn rpc_paths_split_into_service_and_method() {
    assert_eq!(
        split_path("/forest.v1.RegistryService/GetComponent"),
        ("forest.v1.RegistryService", "GetComponent")
    );
    assert_eq!(split_path("/odd"), ("odd", "unknown"));
}

#[test]
fn grpc_status_is_read_from_headers_or_trailers() {
    let mut headers = http::HeaderMap::new();
    assert_eq!(grpc_status(&headers), None);
    headers.insert("grpc-status", "14".parse().unwrap());
    assert_eq!(grpc_status(&headers), Some(14));
    headers.insert("grpc-status", "garbage".parse().unwrap());
    assert_eq!(grpc_status(&headers), None);
}

#[test]
fn only_telemetry_spans_and_warn_events_are_exported() {
    assert!(is_exported("forest::otel", true, Level::INFO));
    assert!(!is_exported("forest::services::project", true, Level::INFO));
    assert!(!is_exported(
        "forest::services::project",
        true,
        Level::TRACE
    ));
    assert!(!is_exported("forest::cli::run", false, Level::INFO));
    assert!(is_exported("forest::cli::run", false, Level::WARN));
    assert!(!is_exported("hyper::client", true, Level::INFO));
    assert!(!is_exported("tonic", false, Level::ERROR));
}

#[test]
fn commands_keep_their_environment_while_telemetry_is_off() {
    let cmd = process::tokio_command("true");
    assert_eq!(cmd.as_std().get_envs().count(), 0);
    let cmd = process::std_command("true");
    assert_eq!(cmd.get_envs().count(), 0);
}
