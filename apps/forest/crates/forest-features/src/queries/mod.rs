//! One folder per query: `queries/<get|list_noun>/`, a plain SELECT through a persistence read
//! model and its `grpc.rs` entry.

pub mod get_policy_script;
pub mod list_policy_scripts;

pub use get_policy_script::*;
pub use list_policy_scripts::*;
