use serde::{Deserialize, Serialize};
use uuid::Uuid;

pub(crate) const CATEGORY: &str = "forest-release-view";

pub(crate) fn stream_id(intent_id: Uuid) -> String {
    format!("{CATEGORY}-{intent_id}")
}

#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, sqlx::FromRow,
)]
pub(crate) struct IntentKey {
    pub(crate) intent_id: Uuid,
    pub(crate) org_id: Uuid,
    pub(crate) project_id: Uuid,
}

/// Invalidates display facts; the payload is never a customer-facing snapshot.
#[derive(Debug, Clone, Serialize, Deserialize, mire::EventData)]
#[serde(untagged)]
#[mire(entity = "forest-release-view")]
pub(crate) enum DisplayNotice {
    #[mire(rename = "intent-display-changed")]
    IntentDisplayChanged(IntentKey),
    GenerationBarrier {
        generation: i64,
    },
}

#[derive(Default)]
pub(crate) struct DisplayNoticeCategory;

impl mire::Aggregate for DisplayNoticeCategory {
    type Event = DisplayNotice;

    fn stream_category() -> &'static str {
        CATEGORY
    }

    // The category carries invalidations, not aggregate state to rebuild.
    fn apply(&mut self, _: &Self::Event) {}
}
