//! One folder per command: `commands/<verb_noun>/`, each holding the handler struct and its
//! `grpc.rs`/`http.rs` entry.

pub mod accept_join_offer;
pub mod add_allowed_domain;
pub mod add_member;
pub mod begin_upload_artifact;
pub mod commit_artifact;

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
pub mod create_environment;
pub mod create_event_sink;
pub mod create_event_subscription;
pub mod create_org_rule_set;
pub mod create_organisation;
pub mod create_policy;
pub mod create_release_pipeline;
pub mod create_trigger;
pub mod delete_app;
pub mod delete_environment;
pub mod delete_event_sink;
pub mod delete_event_subscription;
pub mod delete_org_rule_set;
pub mod delete_policy;
pub mod delete_release_pipeline;
pub mod delete_trigger;
pub mod import_event_sink;
pub mod publish_policy_script;
pub mod reconcile_project_presets;
pub mod record_github_pr_observation;
pub mod relay_outbox;
pub mod remove_allowed_domain;
pub mod remove_member;
pub mod reset_notification_preference;
pub mod retire_policy_script;
pub mod revoke_app_token;
pub mod set_notification_preference;
pub mod set_organisation_visibility;
pub mod set_projection_settings;
pub mod suspend_app;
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
pub mod verify_allowed_domain;
pub mod write_preset_policy;

pub use create_event_sink::*;
pub use create_event_subscription::*;
pub use create_trigger::*;
pub use delete_event_sink::*;
pub use delete_event_subscription::*;
pub use delete_trigger::*;
pub use import_event_sink::*;
pub use publish_policy_script::*;
pub use reset_notification_preference::*;
pub use retire_policy_script::*;
pub use set_notification_preference::*;
pub use set_projection_settings::*;
pub use update_event_sink::*;
pub use update_event_subscription::*;
pub use update_project::UpdateProject;
pub use update_trigger::*;
