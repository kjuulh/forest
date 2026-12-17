//! One read model per file: a trait, a `#[derive(Clone)]` struct over it that features hold, and the
//! `Pg...` implementation whose SQL is the only copy.
//!
//! A read model returns `anyhow::Result` and a struct that owns nothing but a pool, so a feature can
//! clone it freely. Its own error type carries the wording its gRPC mapping turns into a status.

pub mod actor_labels;
pub mod environments;
pub mod error;
pub mod github_pr_observations;
pub mod org_presets;
pub mod organisation_directory;
pub mod organisations;
pub mod policy_scripts;
pub mod pr_preview;
pub mod projection_settings;
pub mod projects;
pub mod release_ancestry;
pub mod release_intents;
pub mod release_pipelines;
pub mod triggers;
