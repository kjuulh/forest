//! One `apply_*` per read model: the single definition of what an event means for the rows that
//! cache it.
//!
//! Each one is a mire `TransactionalEventHandler`, guarded by stream version, so a replayed or
//! older event never moves a row backwards. Built as a handler rather than a closure, the same
//! value runs inside the command's transaction and registers with a `ProjectionRunner` unchanged.

pub mod policies;
pub mod policy_scripts;
pub mod triggers;
