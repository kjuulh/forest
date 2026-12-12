//! Forest's PostgreSQL side.
//!
//! `repositories/` holds each read model as a struct over a trait (`PgPolicyScripts` implementing
//! `PolicyScriptsReadModel`); `projections/` holds one `apply_*` per read model with its
//! `register(builder)`; `event_store.rs` wires mire to the pool. The `migrations/` folder moves here
//! last of all, with a test that the sqlx ledger checksums are unchanged.
//!
//! SQL lives here and nowhere else: a missing row never proves something is gone, and queries are
//! plain SELECTs. This crate depends on the domain, never on the features or the server.
