use mire::EventData;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type")]
pub enum ComponentEvent {
    UploadStarted {
        upload_id: Uuid,
        version: String,
        organisation: String,
        name: String,
    },
    FileUploaded {
        upload_id: Uuid,
        file_path: String,
    },
    ManifestRecorded {
        upload_id: Uuid,
    },
    VersionPublished {
        upload_id: Uuid,
        version: String,
    },
    UploadAborted {
        upload_id: Uuid,
        reason: String,
    },
    VersionUnpublished {
        version: String,
        actor: String,
        reason: Option<String>,
    },
}

impl EventData for ComponentEvent {
    fn event_type(&self) -> &'static str {
        match self {
            ComponentEvent::UploadStarted { .. } => "component.upload_started",
            ComponentEvent::FileUploaded { .. } => "component.file_uploaded",
            ComponentEvent::ManifestRecorded { .. } => "component.manifest_recorded",
            ComponentEvent::VersionPublished { .. } => "component.version_published",
            ComponentEvent::UploadAborted { .. } => "component.upload_aborted",
            ComponentEvent::VersionUnpublished { .. } => "component.version_unpublished",
        }
    }
}
