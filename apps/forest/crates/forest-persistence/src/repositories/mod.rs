//! One read model per file: a trait, a `#[derive(Clone)]` struct over it that features hold, and the
//! `Pg...` implementation whose SQL is the only copy.
//!
//! A read model returns `anyhow::Result` and a struct that owns nothing but a pool, so a feature can
//! clone it freely. Its own error type carries the wording its gRPC mapping turns into a status.

/// The conversions every command error shares: a lost mire race is `Conflict`, everything else is
/// internal, and a missing organisation names itself.
macro_rules! command_error_conversions {
    ($error:ty) => {
        impl From<mire::EventStoreError> for $error {
            fn from(e: mire::EventStoreError) -> Self {
                match e {
                    mire::EventStoreError::ConcurrencyConflict { .. } => Self::Conflict,
                    e => Self::Internal(anyhow::Error::new(e)),
                }
            }
        }

        impl From<forest_pipeline::PipelineError> for $error {
            fn from(e: forest_pipeline::PipelineError) -> Self {
                match e {
                    forest_pipeline::PipelineError::Store(e) => Self::from(e),
                    e => Self::Internal(anyhow::Error::new(e)),
                }
            }
        }

        impl From<crate::repositories::organisations::OrganisationError> for $error {
            fn from(e: crate::repositories::organisations::OrganisationError) -> Self {
                match e {
                    crate::repositories::organisations::OrganisationError::NotFound(name) => {
                        Self::NotFound(format!("organisation {name}"))
                    }
                    crate::repositories::organisations::OrganisationError::Internal(e) => {
                        Self::Internal(e)
                    }
                }
            }
        }
    };
}

pub mod actor_labels;
pub mod approval_notifications;
pub mod approvals;
pub mod approvers;
pub mod apps;
pub mod artifacts;
pub mod destinations;
pub mod environments;
pub mod error;
pub mod event_sinks;
pub mod event_subscriptions;
pub mod github_pr_observations;
pub mod integration_events;
pub mod notifications;
pub mod org_event_log;
pub mod org_presets;
pub mod organisation_directory;
pub mod organisations;
pub mod policies;
pub mod policy_scripts;
pub mod pr_preview;
pub mod projection_settings;
pub mod projects;
pub mod registry;
pub mod registry_writes;
pub mod release_ancestry;
pub mod release_health;
pub mod release_intents;
pub mod release_pipelines;
pub mod release_signals;
pub mod triggers;
