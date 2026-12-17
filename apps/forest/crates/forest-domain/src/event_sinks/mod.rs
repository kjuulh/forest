//! One organisation's external event sinks: the aggregate, its events and the commands that
//! create, change, import and delete one.
//!
//! The stream category, the event type names and their serde shape are unchanged — stored events
//! still have to load — and time, ids and the actor arrive as values on the command.

mod commands;
mod events;
mod mapping;

pub use commands::{
    Changes, EventSinkCommand, EventSinkError, is_valid_name, normalise, prepare_definition,
    validate_name,
};
pub use events::{Definition, EventSinkEvent, Filters};
pub use mapping::compile;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum EventSinkStatus {
    #[default]
    NonExistent,
    Active,
    Deleted,
}

#[derive(Debug, Default, Clone)]
pub struct EventSink {
    pub status: EventSinkStatus,
    pub id: String,
    pub definition: Definition,
    /// Every id this name has had, so a repeated import of a sink that was
    /// deleted since stays deleted.
    pub ids: Vec<String>,
}

impl mire::Aggregate for EventSink {
    type Event = EventSinkEvent;

    fn stream_category() -> &'static str {
        "forest-event-sink"
    }

    fn apply(&mut self, event: &EventSinkEvent) {
        match event {
            EventSinkEvent::Created { id, definition, .. } => {
                self.status = EventSinkStatus::Active;
                self.id = id.clone();
                self.definition = definition.clone();
                if !self.ids.contains(id) {
                    self.ids.push(id.clone());
                }
            }
            EventSinkEvent::Configured { definition, .. } => {
                self.definition = definition.clone();
            }
            EventSinkEvent::Deleted { .. } => {
                self.status = EventSinkStatus::Deleted;
                self.definition = Definition::default();
            }
        }
    }
}

/// Organisation names and sink names both exclude '/', so the id is
/// injective.
pub fn stream_id(organisation: &str, name: &str) -> String {
    format!("{organisation}/{name}")
}

#[cfg(test)]
mod tests;
