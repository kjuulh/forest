//! Who is calling: the actor the gRPC auth layer put on the request.
//!
//! The server re-exports this type, so the handlers that name `crate::actor::Actor` do not have to
//! learn where it lives.

mod actor;

pub use actor::Actor;
