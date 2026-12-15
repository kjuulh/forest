//! Auto-release triggers: the aggregate, its events and the command that writes one.
//!
//! The stream category, the event variant names and their serde shape are unchanged — stored events
//! still have to load — and the id arrives as a value on the command.

mod commands;
mod events;
mod matching;

pub use commands::{TriggerCommand, TriggerError};
pub use events::{TriggerEvent, TriggerPatterns, TriggerTargets};
pub use matching::{
    AnnotationMatchData, InvalidPattern, MatchField, MatchValue, MatchValues, TriggerEvaluation,
    TriggerMatch, evaluate_trigger, matches_trigger,
};

use uuid::Uuid;

/// The resource type an organisation rule set materialises a trigger as.
pub const RESOURCE_TYPE: &str = "trigger";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum TriggerStatus {
    #[default]
    NonExistent,
    Active,
    Deleted,
}

#[derive(Debug, Clone)]
pub struct TriggerAggregate {
    pub status: TriggerStatus,
    pub trigger_id: Option<Uuid>,
    pub project_id: Option<Uuid>,
    pub name: String,
    pub enabled: bool,
    pub patterns: TriggerPatterns,
    pub targets: TriggerTargets,
    pub force_release: bool,
    pub use_pipeline: bool,
}

impl Default for TriggerAggregate {
    fn default() -> Self {
        Self {
            status: TriggerStatus::NonExistent,
            trigger_id: None,
            project_id: None,
            name: String::new(),
            enabled: true,
            patterns: TriggerPatterns::default(),
            targets: TriggerTargets::default(),
            force_release: false,
            use_pipeline: false,
        }
    }
}

impl mire::Aggregate for TriggerAggregate {
    type Event = TriggerEvent;

    fn stream_category() -> &'static str {
        "trigger"
    }

    fn apply(&mut self, event: &TriggerEvent) {
        match event {
            TriggerEvent::Created {
                trigger_id,
                project_id,
                name,
                patterns,
                targets,
                force_release,
                use_pipeline,
            } => {
                self.status = TriggerStatus::Active;
                self.trigger_id = Some(*trigger_id);
                self.project_id = Some(*project_id);
                self.name.clone_from(name);
                self.enabled = true;
                self.patterns.clone_from(patterns);
                self.targets.clone_from(targets);
                self.force_release = *force_release;
                self.use_pipeline = *use_pipeline;
            }
            TriggerEvent::Updated {
                patterns,
                targets,
                force_release,
                use_pipeline,
            } => {
                if let Some(p) = patterns {
                    self.patterns.clone_from(p);
                }
                if let Some(t) = targets {
                    self.targets.clone_from(t);
                }
                if let Some(f) = force_release {
                    self.force_release = *f;
                }
                if let Some(u) = use_pipeline {
                    self.use_pipeline = *u;
                }
            }
            TriggerEvent::EnabledToggled { enabled } => {
                self.enabled = *enabled;
            }
            TriggerEvent::Deleted => {
                self.status = TriggerStatus::Deleted;
            }
        }
    }
}

/// A project's trigger, addressed by project id and name. The stream category is `trigger`.
pub fn stream_key(project_id: &Uuid, name: &str) -> String {
    format!("{project_id}/{name}")
}

#[cfg(test)]
mod tests;
