mod commands;
mod events;
pub mod manifest;
#[cfg(test)]
mod tests;

use std::collections::HashMap;

use mire::Aggregate;
use uuid::Uuid;

pub use commands::{BeginUpload, ComponentCommand};
pub use events::ComponentEvent;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum VersionState {
    Uploading { upload_id: Uuid, has_manifest: bool },
    Published,
    Unpublished,
}

#[derive(Debug, Default)]
pub struct ComponentAggregate {
    pub organisation: String,
    pub name: String,
    pub versions: HashMap<String, VersionState>,
}

impl Aggregate for ComponentAggregate {
    type Event = ComponentEvent;

    fn stream_category() -> &'static str {
        "component"
    }

    fn apply(&mut self, event: &ComponentEvent) {
        match event {
            ComponentEvent::UploadStarted {
                upload_id,
                version,
                organisation,
                name,
            } => {
                self.organisation.clone_from(organisation);
                self.name.clone_from(name);
                self.versions.insert(
                    version.clone(),
                    VersionState::Uploading {
                        upload_id: *upload_id,
                        has_manifest: false,
                    },
                );
            }
            ComponentEvent::FileUploaded { .. } => {}
            ComponentEvent::ManifestRecorded { upload_id } => {
                for state in self.versions.values_mut() {
                    if let VersionState::Uploading {
                        upload_id: id,
                        has_manifest,
                    } = state
                        && id == upload_id
                    {
                        *has_manifest = true;
                    }
                }
            }
            ComponentEvent::VersionPublished { version, .. } => {
                self.versions
                    .insert(version.clone(), VersionState::Published);
            }
            ComponentEvent::UploadAborted { upload_id, .. } => {
                self.versions
                    .retain(|_, v| !matches!(v, VersionState::Uploading { upload_id: id, .. } if id == upload_id));
            }
            ComponentEvent::VersionUnpublished { version, .. } => {
                self.versions
                    .insert(version.clone(), VersionState::Unpublished);
            }
        }
    }
}

pub fn stream_key(organisation: &str, name: &str) -> String {
    format!("{organisation}/{name}")
}
