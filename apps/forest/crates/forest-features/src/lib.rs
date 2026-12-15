//! Forest's use cases.
//!
//! Only three kinds live here: `commands/<verb_noun>/`, `queries/<get|list_noun>/` and
//! `sagas/<noun_phrase>/`. Each feature is a `#[derive(Clone)]` handler struct with `new(deps)` and
//! an `async handle(..)`, plus the entries it actually has: `grpc.rs`, and `http.rs`/`cron.rs`/
//! `wake.rs` only where a webhook, a schedule or a subscription calls it.
//!
//! No conversions (that is `forest-grpc-mapping`) and no SQL (that is `forest-persistence`).
//! `features_are_only_commands_queries_and_sagas` in the server's `module_dependencies` test
//! enforces the folder set.

pub mod commands;
pub mod queries;
pub mod sagas;

pub use commands::*;
pub use queries::*;
