//! One folder per query: `queries/<get|list_noun>/`, a plain SELECT through a persistence read
//! model and its `grpc.rs` or `http.rs` entry.

pub mod evaluate_triggers;
pub mod get_environment;
pub mod get_policy_script;
pub mod get_projection_settings;
pub mod list_environments;
pub mod list_policy_scripts;
pub mod list_triggers;

pub use evaluate_triggers::*;
pub use get_policy_script::*;
pub use get_projection_settings::*;
pub use list_policy_scripts::*;
pub use list_triggers::*;
