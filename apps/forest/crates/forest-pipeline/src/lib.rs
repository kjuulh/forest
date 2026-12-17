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
//!
//! Two things shiitake's pipeline deliberately does not give forest, because both would be new
//! behaviour: a snapshot (`snapshot_if_due`/`load_snapshotted`) and an outbox effect. A lost race
//! comes back as [`PipelineError::Store`] holding mire's `ConcurrencyConflict`; it is never retried
//! here, exactly as forest's stores behave today.

mod unit_of_work;

use mire::EventStore;

pub use unit_of_work::{CommandBatch, Outcome, handled};

/// A command write failed. The caller must discard its batch on this error.
#[derive(Debug, thiserror::Error)]
pub enum PipelineError {
    #[error(transparent)]
    Store(#[from] mire::EventStoreError),
    /// The inline projection refused. Preserve the underlying error chain.
    #[error(transparent)]
    Project(#[from] anyhow::Error),
}

impl PipelineError {
    pub fn is_concurrency_conflict(&self) -> bool {
        matches!(
            self,
            Self::Store(mire::EventStoreError::ConcurrencyConflict { .. })
        )
    }
}

#[derive(Clone)]
pub struct CommandPipeline {
    store: EventStore,
}

impl CommandPipeline {
    pub fn new(store: EventStore) -> Self {
        Self { store }
    }

    pub fn store(&self) -> &EventStore {
        &self.store
    }
}
