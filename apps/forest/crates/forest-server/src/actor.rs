//! Who is calling. The type lives in the domain; this re-export keeps every caller that says
//! `crate::actor::Actor` working, including `grpc/authorize.rs` and the acceptance tests.
pub use forest_domain::identity::Actor;
