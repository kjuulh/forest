use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

pub const CATEGORY: &str = "forest-projection-settings";
pub const STREAM: &str = "forest-projection-settings-release-intent-display";
pub const MAX_REASON_BYTES: usize = 512;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Values {
    pub generation: Option<i64>,
    pub strong_reads: bool,
    pub activate: bool,
}

impl Default for Values {
    fn default() -> Self {
        Self {
            generation: None,
            strong_reads: true,
            activate: false,
        }
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Snapshot {
    pub revision: i64,
    pub values: Values,
}

#[derive(Debug, Clone, Copy, Default)]
pub struct Overrides {
    pub generation: Option<i64>,
    pub strong_reads: Option<bool>,
    pub activate: Option<bool>,
    pub disabled: bool,
}

impl Overrides {
    pub fn effective(self, desired: Values) -> Values {
        if self.disabled {
            return Values::default();
        }
        let generation = self.generation.or(desired.generation);
        Values {
            generation,
            strong_reads: self.strong_reads.unwrap_or(desired.strong_reads),
            activate: generation.is_some()
                && self
                    .activate
                    .unwrap_or(generation == desired.generation && desired.activate),
        }
    }

    /// What a replica runs and serves. With no settings recorded (revision zero) the environment
    /// alone decides, exactly as before runtime settings existed: unset strong reads let an
    /// active generation serve, and an already active generation keeps running beside a rebuild.
    pub fn plan(self, snapshot: Snapshot) -> Plan {
        let values = self.resolve(snapshot);
        if snapshot.revision == 0 {
            Plan {
                values,
                strong_reads: values.strong_reads,
                keep_active: values.generation.is_some(),
            }
        } else {
            Plan {
                values,
                strong_reads: !(values.activate && !values.strong_reads),
                keep_active: false,
            }
        }
    }

    pub fn resolve(self, snapshot: Snapshot) -> Values {
        if snapshot.revision != 0 {
            return self.effective(snapshot.values);
        }
        if self.disabled {
            return Values::default();
        }
        Values {
            generation: self.generation,
            strong_reads: self.strong_reads.unwrap_or(false),
            activate: self.generation.is_some() && self.activate.unwrap_or(false),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Plan {
    pub values: Values,
    pub strong_reads: bool,
    pub keep_active: bool,
}

/// Absolute: the stream head alone carries the whole state, the reservation high-water included.
#[derive(Clone, Serialize, Deserialize, mire::EventData)]
#[mire(event_type = "forest-projection-settings.settings-changed")]
pub struct SettingsChanged {
    pub values: Values,
    pub highest_generation: i64,
    pub reason: String,
    pub actor_id: Uuid,
    pub actor_type: String,
    pub request_id: Option<String>,
    pub changed_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("{0}")]
pub struct Invalid(pub &'static str);

impl SettingsChanged {
    /// A stored head that breaks these is refused like an unreadable one, before any override
    /// or revision fence acts on it.
    pub fn validate(&self) -> Result<(), Invalid> {
        if self.highest_generation < 0 {
            return Err(Invalid("the reservation high-water is negative"));
        }
        match self.values.generation {
            Some(generation) if generation <= 0 => Err(Invalid("generation must be positive")),
            Some(generation) if generation > self.highest_generation => {
                Err(Invalid("generation exceeds the reservation high-water"))
            }
            None if self.values.activate => Err(Invalid("activation requires a generation")),
            _ => Ok(()),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Check {
    Reserve(i64),
    Ready(i64),
    None,
}

pub fn reason(reason: &str) -> Result<&str, Invalid> {
    let reason = reason.trim();
    if reason.is_empty() || reason.len() > MAX_REASON_BYTES {
        return Err(Invalid("reason must be 1–512 bytes after trimming"));
    }
    Ok(reason)
}

pub fn check(current: Values, values: Values) -> Result<Check, Invalid> {
    match values.generation {
        Some(generation) if generation <= 0 => Err(Invalid("generation must be positive")),
        Some(generation) if Some(generation) != current.generation => {
            Ok(Check::Reserve(generation))
        }
        Some(generation) if values.activate => Ok(Check::Ready(generation)),
        None if values.activate => Err(Invalid("activation requires a generation")),
        _ => Ok(Check::None),
    }
}

pub fn reserve(
    generation: i64,
    highest_generation: i64,
    max_registered: Option<i64>,
    values: Values,
) -> Result<i64, Invalid> {
    if generation <= highest_generation.max(max_registered.unwrap_or_default()) {
        return Err(Invalid(
            "generation must exceed all previously reserved or registered generations",
        ));
    }
    if !values.strong_reads || values.activate {
        return Err(Invalid(
            "a new generation must start in shadow mode with strong reads",
        ));
    }
    Ok(generation)
}

#[cfg(test)]
mod tests;
