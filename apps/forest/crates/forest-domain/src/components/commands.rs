use anyhow::{Context, bail};
use mire::Command;
use uuid::Uuid;

use super::{ComponentAggregate, ComponentEvent, VersionState};

pub struct BeginUpload<'a, F> {
    pub organisation: &'a str,
    pub name: &'a str,
    pub version: &'a str,
    pub new_id: F,
}

impl<F: FnOnce() -> Uuid> Command for BeginUpload<'_, F> {
    type Aggregate = ComponentAggregate;
    type Error = anyhow::Error;
    type Events = Vec<ComponentEvent>;

    fn handle(self, component: &ComponentAggregate) -> anyhow::Result<Self::Events> {
        let Self {
            organisation,
            name,
            version,
            new_id,
        } = self;
        let superseded = match component.versions.get(version) {
            Some(VersionState::Published) => bail!(
                "component {}/{} version {} is already published",
                organisation,
                name,
                version
            ),
            Some(VersionState::Uploading { upload_id, .. }) => Some(*upload_id),
            _ => None,
        };

        let mut events = Vec::with_capacity(1 + usize::from(superseded.is_some()));
        if let Some(upload_id) = superseded {
            events.push(ComponentEvent::UploadAborted {
                upload_id,
                reason: "superseded by new upload".into(),
            });
        }
        let upload_id = new_id();
        events.push(ComponentEvent::UploadStarted {
            upload_id,
            version: version.to_string(),
            organisation: organisation.to_string(),
            name: name.to_string(),
        });
        Ok(events)
    }
}

pub enum ComponentCommand<'a> {
    UploadFile {
        upload_id: Uuid,
        file_path: &'a str,
    },
    UnpublishVersion {
        version: &'a str,
        actor: &'a str,
        reason: Option<&'a str>,
    },
    AbortUpload {
        upload_id: Uuid,
        reason: &'a str,
    },
    RecordManifest {
        upload_id: Uuid,
    },
    PublishVersion {
        upload_id: Uuid,
        require_manifest: bool,
    },
}

impl Command for ComponentCommand<'_> {
    type Aggregate = ComponentAggregate;
    type Error = anyhow::Error;
    type Events = Vec<ComponentEvent>;

    fn handle(self, component: &ComponentAggregate) -> anyhow::Result<Self::Events> {
        match self {
            Self::UploadFile {
                upload_id,
                file_path,
            } => {
                component.require_active_upload(upload_id)?;
                Ok(vec![ComponentEvent::FileUploaded {
                    upload_id,
                    file_path: file_path.to_string(),
                }])
            }
            Self::UnpublishVersion {
                version,
                actor,
                reason,
            } => component.unpublish_version(version, actor, reason),
            Self::AbortUpload { upload_id, reason } => {
                if component.active_upload(upload_id).is_none() {
                    return Ok(Vec::new());
                }
                Ok(vec![ComponentEvent::UploadAborted {
                    upload_id,
                    reason: reason.to_string(),
                }])
            }
            Self::RecordManifest { upload_id } => {
                component.require_active_upload(upload_id)?;
                Ok(vec![ComponentEvent::ManifestRecorded { upload_id }])
            }
            Self::PublishVersion {
                upload_id,
                require_manifest,
            } => component.publish_version(upload_id, require_manifest),
        }
    }
}

impl ComponentAggregate {
    fn active_upload(&self, upload_id: Uuid) -> Option<(&str, bool)> {
        self.versions
            .iter()
            .find_map(|(version, state)| match state {
                VersionState::Uploading {
                    upload_id: id,
                    has_manifest,
                } if *id == upload_id => Some((version.as_str(), *has_manifest)),
                _ => None,
            })
    }

    fn require_active_upload(&self, upload_id: Uuid) -> anyhow::Result<(&str, bool)> {
        self.active_upload(upload_id)
            .with_context(|| format!("upload {} is not active", upload_id))
    }

    fn unpublish_version(
        &self,
        version: &str,
        actor: &str,
        reason: Option<&str>,
    ) -> anyhow::Result<Vec<ComponentEvent>> {
        match self.versions.get(version) {
            Some(VersionState::Published) => Ok(vec![ComponentEvent::VersionUnpublished {
                version: version.to_string(),
                actor: actor.to_string(),
                reason: reason.map(str::to_string),
            }]),
            Some(VersionState::Unpublished) => Ok(Vec::new()),
            Some(VersionState::Uploading { .. }) => bail!(
                "version {} is in-flight, not Published; use abort_upload to cancel",
                version
            ),
            None => bail!("version {} not found", version),
        }
    }

    fn publish_version(
        &self,
        upload_id: Uuid,
        require_manifest: bool,
    ) -> anyhow::Result<Vec<ComponentEvent>> {
        let (version, has_manifest) = self.require_active_upload(upload_id)?;
        if require_manifest && !has_manifest {
            bail!(
                "upload {} cannot be committed: no manifest recorded \
                 (call publish_manifest before commit_upload)",
                upload_id
            );
        }
        Ok(vec![ComponentEvent::VersionPublished {
            upload_id,
            version: version.to_string(),
        }])
    }
}
