//! The outside world, behind ports the rest of forest can hold.
//!
//! `ports/` holds the effect ports and their live adapters (object store/S3, KMS secret store,
//! NATS, ECS, DNS, flux, Kubernetes, the forage client, the terraform executor, and the clock).
//! `runtime/` holds the long-lived hosts: the projection runner, the `ReadModelFreshness` port, the
//! gRPC auth layer and `authorize`, telemetry, and the drain/lifecycle hosts.
//!
//! It knows the domain and the pipeline, never the features and never the server's composition.
//! A feature asks for a port; only the server decides which adapter it gets.

pub mod github_release_oidc;
pub mod ports;
pub mod runtime;
