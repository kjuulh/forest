//! One folder per command: `commands/<verb_noun>/`, each holding the handler struct and its
//! `grpc.rs`/`http.rs` entry.

pub mod accept_join_offer;
pub mod add_allowed_domain;
pub mod add_member;
pub mod configure_org_rule_sets;
pub mod create_environment;
pub mod create_organisation;
pub mod create_trigger;
pub mod delete_environment;
pub mod delete_trigger;
pub mod publish_policy_script;
pub mod reconcile_project_presets;
pub mod record_github_pr_observation;
pub mod relay_outbox;
pub mod remove_allowed_domain;
pub mod remove_member;
pub mod retire_policy_script;
pub mod set_organisation_visibility;
pub mod set_projection_settings;
pub mod update_environment;
pub mod update_member_role;
pub mod update_project;
pub mod update_trigger;
pub mod verify_allowed_domain;
pub mod write_preset_policy;

pub use create_trigger::*;
pub use delete_trigger::*;
pub use publish_policy_script::*;
pub use retire_policy_script::*;
pub use set_projection_settings::*;
pub use update_project::UpdateProject;
pub use update_trigger::*;
