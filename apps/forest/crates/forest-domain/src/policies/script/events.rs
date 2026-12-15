use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

/// One organisation release-decision policy. Each publish carries the whole
/// script so any past version can explain the evaluation that used it. The
/// stream is bounded instead of snapshotted: at most [`MAX_VERSIONS`]
/// publishes of at most 32 KiB, so a replay reads under 7 MB.
///
/// The serde shape is the stored contract, so `tests.rs` pins it and the
/// `event_type` mire derives: a change to either stops old events loading.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, mire::EventData)]
#[serde(tag = "type", rename_all = "snake_case")]
#[mire(entity = "forest-policy-script")]
pub enum PolicyScriptEvent {
    Published {
        organisation: String,
        name: String,
        version: u32,
        hash: String,
        script: String,
        published_by: String,
        at: DateTime<Utc>,
    },
    Retired {
        version: u32,
        retired_by: String,
        at: DateTime<Utc>,
    },
}
