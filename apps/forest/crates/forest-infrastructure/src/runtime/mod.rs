//! The long-lived hosts: the gRPC auth layer and `authorize`, the projection runner and read-model
//! freshness port, telemetry, and the drain and lifecycle hosts.

pub mod authorize;
pub mod connect;
pub mod platform_only;
pub mod temp_dir;
