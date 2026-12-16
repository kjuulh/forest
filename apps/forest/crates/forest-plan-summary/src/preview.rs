//! Bounded transport for already-masked OpenTofu stdout. The full text is in Forest logs.

use serde::{Deserialize, Serialize};

const MAX_BYTES: usize = 12 * 1024;

#[derive(Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PreviewDiff {
    text: String,
    truncated: bool,
    // Older producers included these fields. Do not write them on new plans.
    #[serde(rename = "incomplete", default, skip_serializing)]
    _incomplete: bool,
    #[serde(rename = "warnings", default, skip_serializing)]
    _warnings: usize,
}

impl PreviewDiff {
    pub fn from_masked_plan(display: &str) -> Self {
        // Refresh can fill the budget before OpenTofu reaches the actual plan.
        // Keep a contiguous tail, never reconstruct individual resource blocks.
        let start = if display.len() <= MAX_BYTES {
            0
        } else {
            let start = display.ceil_char_boundary(display.len() - MAX_BYTES);
            display[start..]
                .find('\n')
                .filter(|&newline| newline + 1 < MAX_BYTES / 2)
                .map_or(start, |newline| start + newline + 1)
        };
        Self {
            text: display[start..].to_owned(),
            truncated: start != 0,
            ..Self::default()
        }
    }

    pub fn read(json: &str) -> Option<Self> {
        if json.len() > 6 * MAX_BYTES + 256 {
            return None;
        }
        let diff: Self = serde_json::from_str(json).ok()?;
        (diff.text.len() <= MAX_BYTES).then_some(diff)
    }

    pub fn text(&self) -> &str {
        &self.text
    }

    pub fn truncated(&self) -> bool {
        self.truncated
    }
}

#[cfg(test)]
mod tests;
