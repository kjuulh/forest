//! One folder per command: `commands/<verb_noun>/`, each holding the handler struct and its
//! `grpc.rs`/`http.rs` entry.

pub mod abort_component_upload;
pub mod accept_join_offer;
pub mod acknowledge_events;
pub mod add_allowed_domain;
pub mod add_member;
pub mod begin_component_upload;
pub mod begin_upload_artifact;
pub mod commit_artifact;
pub mod commit_component_upload;

use forest_domain::event_sinks::{self, Definition};
use forest_infrastructure::ports::secret_refs::SecretRefs;
use forest_persistence::repositories::event_sinks::EventSinksError;

/// Normalises and compiles the definition, then requires its credential to name an existing secret
/// of the organisation. The one check every event-sink write command runs before deciding.
pub(crate) async fn checked_definition(
    organisation: &str,
    definition: Definition,
    secrets: &SecretRefs,
) -> Result<Definition, EventSinksError> {
    let definition =
        event_sinks::prepare_definition(definition).map_err(EventSinksError::from_domain)?;
    if let Some(credential) = &definition.credential
        && !secrets.exists(organisation, credential).await?
    {
        return Err(EventSinksError::Invalid(format!(
            "the credential '{credential}' is not a secret of organisation {organisation}"
        )));
    }
    Ok(definition)
}

pub mod configure_org_rule_sets;
pub mod create_app;
pub mod create_app_token;
pub mod create_destination;
pub mod create_environment;
pub mod create_event_sink;
pub mod create_event_subscription;
pub mod create_org_rule_set;
pub mod create_organisation;
pub mod create_policy;
pub mod create_release_pipeline;
pub mod create_trigger;
pub mod delete_app;
pub mod delete_destination;
pub mod delete_environment;
pub mod delete_event_sink;
pub mod delete_event_subscription;
pub mod delete_org_rule_set;
pub mod delete_policy;
pub mod delete_release_pipeline;
pub mod delete_trigger;
mod destination_support;
pub mod import_event_sink;
pub mod move_destination_metadata_to_secret;
pub mod publish_component_manifest;
pub mod publish_policy_script;
pub mod reconcile_project_presets;
pub mod record_approval_notification;
pub mod record_github_pr_observation;
mod registry_support;
pub mod relay_outbox;
pub mod remove_allowed_domain;
pub mod remove_member;
pub mod report_health;
pub mod report_signal;
pub mod reset_notification_preference;
pub mod retire_policy_script;
pub mod revoke_app_token;
pub mod set_notification_preference;
pub mod set_organisation_visibility;
pub mod set_projection_settings;
pub mod suspend_app;
pub mod unpublish_component_version;
pub mod update_destination;
pub mod update_environment;
pub mod update_event_sink;
pub mod update_event_subscription;
pub mod update_member_role;
pub mod update_org_rule_set;
pub mod update_policy;
pub mod update_project;
pub mod update_release_pipeline;
pub mod update_trigger;
pub mod upload_artifact;
pub mod upload_component_binary;
pub mod upload_component_file;
pub mod verify_allowed_domain;
pub mod write_preset_policy;

pub use acknowledge_events::AcknowledgeEvents;
pub use create_event_sink::*;
pub use create_event_subscription::*;
pub use create_trigger::*;
pub use delete_event_sink::*;
pub use delete_event_subscription::*;
pub use delete_trigger::*;
pub use import_event_sink::*;
pub use publish_policy_script::*;
pub use report_health::{RecordReleaseHealth, ReportHealth};
pub use report_signal::*;
pub use reset_notification_preference::*;
pub use retire_policy_script::*;
pub use set_notification_preference::*;
pub use set_projection_settings::*;
pub use update_event_sink::*;
pub use update_event_subscription::*;
pub use update_project::UpdateProject;
pub use update_trigger::*;

fn component_recorded(
    result: Result<
        forest_pipeline::Outcome<forest_domain::components::ComponentAggregate, anyhow::Error>,
        forest_pipeline::PipelineError,
    >,
) -> anyhow::Result<bool> {
    use forest_pipeline::Outcome;
    match result.map_err(component_pipeline_error)? {
        Outcome::Recorded(_) => Ok(true),
        Outcome::Unchanged(_) => Ok(false),
        Outcome::Refused(error) => Err(error),
    }
}

fn component_pipeline_error(error: forest_pipeline::PipelineError) -> anyhow::Error {
    match error {
        forest_pipeline::PipelineError::Store(error) => error.into(),
        forest_pipeline::PipelineError::Project(error) => error,
    }
}

async fn finish_component_object<T>(
    result: anyhow::Result<T>,
    objects: &forest_infrastructure::ports::object_store::ObjectStore,
    key: &str,
) -> anyhow::Result<T> {
    if let Err(e) = &result {
        tracing::warn!(target: "forest_server::services::component_aggregate", "DB write failed after S3 upload, cleaning up S3 object: {e:#}");
        let _ = objects.delete(key).await;
    }
    result
}
