//! One folder per query: `queries/<get|list_noun>/`, a plain SELECT through a persistence read
//! model and its `grpc.rs` or `http.rs` entry.

pub mod evaluate_triggers;
pub mod get_app;
pub mod get_artifact_files;
pub mod get_artifact_spec;
pub mod get_environment;
pub mod get_event_sink;
pub mod get_notification_preferences;
pub mod get_organisation;
pub mod get_policy_script;
pub mod get_projection_settings;
pub mod get_stored_artifact;
pub mod get_user_notification_preferences;
pub mod get_visibility;
pub mod list_allowed_domains;
pub mod list_app_tokens;
pub mod list_apps;
pub mod list_environments;
pub mod list_event_sinks;
pub mod list_event_subscriptions;
pub mod list_join_offers;
pub mod list_members;
pub mod list_my_organisations;
pub mod list_notifications;
pub mod list_org_rule_sets;
pub mod list_policies;
pub mod list_policy_scripts;
pub mod list_release_pipelines;
pub mod list_triggers;
pub mod search_organisations;

pub use evaluate_triggers::*;
pub use get_event_sink::*;
pub use get_notification_preferences::*;
pub use get_policy_script::*;
pub use get_projection_settings::*;
pub use get_user_notification_preferences::*;
pub use list_event_sinks::*;
pub use list_event_subscriptions::*;
pub use list_notifications::*;
pub use list_policy_scripts::*;
pub use list_triggers::*;
