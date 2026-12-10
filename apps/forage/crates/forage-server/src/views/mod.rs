#[rustfmt::skip]
#[allow(clippy::all, unused)]
mod compiled {
    include!(concat!(env!("OUT_DIR"), "/sedge.rs"));
}
pub use compiled::*;

pub mod chrome;
pub mod models;
pub mod release;
pub mod release_graph;
pub mod org_settings;
pub mod event_sinks;
pub mod secrets;
pub mod project_settings;
pub mod destinations;
pub mod projects;
pub mod account;
pub mod org_pages;
pub mod auth;
pub mod catalogue;
