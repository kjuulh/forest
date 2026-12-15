//! Forest's PostgreSQL side.
//!
//! `repositories/` holds each read model as a struct over a trait (`PgPolicyScripts` implementing
//! `PolicyScriptsReadModel`); `projections/` holds one version-guarded `apply_*` per read model as a
//! mire `TransactionalEventHandler`, which the pipeline runs in the command's transaction and a
//! `ProjectionRunner` registers unchanged; `event_store.rs` wires mire to the pool. The `migrations/`
//! folder moves here last of all, with a test that the sqlx ledger checksums are unchanged.
//!
//! SQL lives here and nowhere else: a missing row never proves something is gone, and queries are
//! plain SELECTs. This crate depends on the domain, never on the features or the server.

pub mod native_route;
pub mod outbox;
pub mod projections;
pub mod repositories;
pub mod terraform_state;
