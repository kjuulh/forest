//! One folder per command: `commands/<verb_noun>/`, each holding the handler struct and its
//! `grpc.rs`/`http.rs` entry.

pub mod publish_policy_script;
pub mod relay_outbox;
pub mod retire_policy_script;
pub mod set_projection_settings;

pub use publish_policy_script::*;
pub use retire_policy_script::*;
pub use set_projection_settings::*;
