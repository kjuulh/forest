mod publication;
mod upload;

use forest_domain::components::{ComponentAggregate, ComponentEvent};
use mire::{HandledEvent, TransactionalEventHandler};
use sqlx::PgConnection;

/// These rows stay inline: they lack stream-version guards, and manifest contents are not in the event.
pub enum ComponentRows {
    Begin,
    File,
    Commit {
        organisation: String,
        name: String,
    },
    Abort,
    Unpublish {
        organisation: String,
        name: String,
    },
    Manifest {
        json: String,
        hash: String,
        shape: &'static str,
    },
}

impl TransactionalEventHandler for ComponentRows {
    type Aggregate = ComponentAggregate;

    async fn handle(
        &self,
        event: HandledEvent<ComponentEvent>,
        conn: &mut PgConnection,
    ) -> anyhow::Result<()> {
        match (self, event.event) {
            (
                Self::Begin,
                ComponentEvent::UploadStarted {
                    upload_id,
                    version,
                    organisation,
                    name,
                },
            ) => Self::begin(conn, upload_id, &organisation, &name, &version).await,
            // Superseding an upload replaces its staging row through the UploadStarted upsert.
            (Self::Begin, ComponentEvent::UploadAborted { .. }) => Ok(()),
            (
                Self::File,
                ComponentEvent::FileUploaded {
                    upload_id,
                    file_path,
                },
            ) => Self::file(conn, upload_id, &file_path).await,
            (
                Self::Commit { organisation, name },
                ComponentEvent::VersionPublished { upload_id, version },
            ) => Self::commit(conn, upload_id, organisation, name, &version).await,
            (Self::Abort, ComponentEvent::UploadAborted { upload_id, .. }) => {
                Self::abort(conn, upload_id).await
            }
            (
                Self::Unpublish { organisation, name },
                ComponentEvent::VersionUnpublished { version, .. },
            ) => Self::unpublish(conn, organisation, name, &version).await,
            (
                Self::Manifest { json, hash, shape },
                ComponentEvent::ManifestRecorded { upload_id },
            ) => Self::manifest(conn, upload_id, json, hash, shape).await,
            _ => unreachable!("a component decision must use its matching projection"),
        }
    }
}
