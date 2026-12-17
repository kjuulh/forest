//! Forest's domain: the rules, as plain data and pure functions.
//!
//! Aggregates (`mire::Aggregate::apply`), events (`EventData`, `#[mire(entity)]`), mire commands
//! (whose `handle` decides), value objects and policies, one folder per bounded context
//! (`releases/`, `approvals/`, `policies/`, `components/`, `destinations/`, `secrets/`, `identity/`,
//! `events/`, ...).
//!
//! Nothing else belongs here. No `sqlx`, `tokio`, `tonic`, `aws-*` or `async-nats` dependency, and
//! no clock: the time, the ids and the actor arrive as values on the command. The rules are in
//! `docs/architecture/layout.md`; `tests/no_io_dependencies.rs` guards them.

pub mod approvals;
pub mod approvers;
pub mod apps;
pub mod artifacts;
pub mod components;
pub mod destinations;
pub mod direct_route;
pub mod event_sinks;
pub mod identity;
pub mod org_presets;
pub mod organisation_domains;
pub mod organisation_members;
pub mod pipeline_graph;
pub mod policies;
pub mod pr_preview;
pub mod pr_publication;
pub mod preset_selection;
pub mod projects;
pub mod provider_env;
pub mod release_health;
pub mod release_logs;
pub mod release_pipelines;
pub mod release_signals;
pub mod releases;
pub mod secret_reference;
pub mod terraform_diagnostics;
pub mod terraform_output_values;
pub mod terraform_state;
pub mod triggers;
