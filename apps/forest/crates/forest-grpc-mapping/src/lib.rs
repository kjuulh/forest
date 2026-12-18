//! The wire edge, in one place.
//!
//! proto to domain conversions, errors to `tonic::Status` with forest's stable codes and messages,
//! and the helpers the handlers share today by accident: `GrpcErrorExt`, the `to_status` mappings
//! and actor labels.
//!
//! It may see the generated `forest-grpc-interface` types and the persistence read models. It holds
//! no business logic: a conversion that decides something belongs in the domain instead.

pub mod approvals;
pub mod apps;
pub mod artifacts;
pub mod destinations;
pub mod environments;
pub mod error;
pub mod event_sinks;
pub mod event_subscriptions;
pub mod events;
pub mod notifications;
pub mod org_rules;
pub mod organisations;
pub mod policies;
pub mod policy_scripts;
pub mod projection_settings;
pub mod projects;
pub mod registry;
pub mod release_health;
pub mod release_pipelines;
pub mod release_signals;
pub mod triggers;
