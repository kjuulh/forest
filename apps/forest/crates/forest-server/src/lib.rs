#![allow(dead_code, clippy::too_many_arguments)]

pub mod actor;
pub mod assertions;
pub mod build_info;
pub mod cli;
pub mod domains;
mod event_store;
mod repositories;
pub mod tls;
pub use repositories::oauth_apps::OAuthAppRepository;
mod servehttp;
pub mod services;

mod checks;
pub mod dns;

mod native_credentials;

mod state;
pub use state::*;

pub mod destination_services;
pub mod destinations;
pub mod event_sinks;

pub mod grpc;
mod features {
    pub(crate) mod get_release_intent {
        pub(crate) mod rpc;
    }
}
mod infrastructure {
    pub(crate) mod runtime {
        pub(crate) mod release_intent_projection;
        pub(crate) mod release_intent_rpc;
    }
}
mod observability {
    pub(crate) mod projection_freshness;
}
mod persistence {
    pub(crate) mod projections {
        pub(crate) mod release_intent_lookup;
    }
    pub(crate) mod repositories {
        pub(crate) mod release_intent_display_capture;
        pub(crate) mod release_intents;
    }
}
mod queries {
    pub(crate) mod get_release_intent;
    pub(crate) mod release_intent_display;
}
pub mod intent_coordinator;
pub mod lifecycle;
pub mod oauth_reaper;
pub mod release_drain;
pub mod release_reaper;
pub mod replicas;
pub mod runner_manager;
pub mod scheduler;
pub mod secret_refs;
pub mod secrets;
mod temp_dir;

pub mod object_store;
pub mod oci_registry;
pub mod tokens;
pub mod webhooks;
