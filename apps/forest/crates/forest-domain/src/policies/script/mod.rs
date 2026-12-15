//! One organisation's release-decision policies: the aggregate, its events and the command that
//! publishes or retires one.
//!
//! The stream category, the event variant names and their serde shape are unchanged — stored
//! events still have to load — and time arrives as a value on the command.

mod commands;
mod events;

pub use commands::{PolicyScriptCommand, PolicyScriptError};
pub use events::PolicyScriptEvent;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum PolicyScriptStatus {
    #[default]
    NonExistent,
    Active,
    Retired,
}

#[derive(Debug, Default, Clone)]
pub struct PolicyScript {
    pub status: PolicyScriptStatus,
    pub version: u32,
    pub hash: String,
}

impl mire::Aggregate for PolicyScript {
    type Event = PolicyScriptEvent;

    fn stream_category() -> &'static str {
        "forest-policy-script"
    }

    fn apply(&mut self, event: &PolicyScriptEvent) {
        match event {
            PolicyScriptEvent::Published { version, hash, .. } => {
                self.status = PolicyScriptStatus::Active;
                self.version = *version;
                self.hash = hash.clone();
            }
            PolicyScriptEvent::Retired { .. } => self.status = PolicyScriptStatus::Retired,
        }
    }
}

/// Organisation names and policy names both exclude '/', so the id is
/// injective.
pub const MAX_VERSIONS: u32 = 200;

pub fn stream_id(organisation: &str, name: &str) -> String {
    format!("{organisation}/{name}")
}

pub fn is_valid_name(name: &str) -> bool {
    let bytes = name.as_bytes();
    !bytes.is_empty()
        && bytes.len() <= 63
        && (bytes[0].is_ascii_lowercase() || bytes[0].is_ascii_digit())
        && bytes
            .iter()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || *b == b'-')
}

#[cfg(test)]
mod tests;
