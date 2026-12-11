use serde::{Deserialize, Serialize};
use uuid::Uuid;

pub(crate) const CATEGORY: &str = "forest-release-view";

pub(crate) fn stream_id(intent_id: Uuid) -> String {
    format!("{CATEGORY}-{intent_id}")
}

/// Invalidates display facts; the payload is never a customer-facing snapshot.
#[derive(Debug, Clone, Serialize, Deserialize, mire::EventData)]
#[mire(event_type = "forest-release-view.intent-display-changed")]
pub(crate) struct IntentDisplayChanged {
    pub(crate) org_id: Uuid,
    pub(crate) project_id: Uuid,
    pub(crate) intent_id: Uuid,
}
