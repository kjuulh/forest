//! The one write path for forest commands.
//!
//! `CommandPipeline::record` and `record_in` load the aggregate, let the command decide, save the
//! events and run the caller's inline projection inside the same `TransactionScope`, then commit.
//! They return `Outcome::{Recorded, Unchanged, Refused}`; `Unchanged` is today's `save_with` no-op
//! (`!has_pending` to `Ok(())`). Copied from shiitake-pipeline without snapshots: forest has none,
//! and writing one would be new behaviour.
//!
//! This is the only crate that opens a transaction for a command. Features call the pipeline;
//! they never see a `TransactionScope` themselves.
