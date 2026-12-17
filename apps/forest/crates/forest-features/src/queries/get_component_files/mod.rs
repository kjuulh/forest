mod grpc;

pub use grpc::ComponentFilesStream;

use forest_infrastructure::{
    ports::object_store::{ObjectStore, keys},
    runtime::authorize::Authorizer,
};
use forest_persistence::repositories::registry::RegistryReads;
use futures::{SinkExt, channel::mpsc};
use uuid::Uuid;

pub enum FileEvent {
    File { path: String, contents: Vec<u8> },
    Done,
}

#[derive(Clone)]
pub struct GetComponentFiles {
    reads: RegistryReads,
    objects: ObjectStore,
    auth: Authorizer,
}

impl GetComponentFiles {
    pub fn new(reads: RegistryReads, objects: ObjectStore, auth: Authorizer) -> Self {
        Self {
            reads,
            objects,
            auth,
        }
    }

    pub fn handle(&self, component_id: Uuid) -> mpsc::Receiver<anyhow::Result<FileEvent>> {
        let (tx, rx) = mpsc::channel(10);
        let reads = self.reads.clone();
        let objects = self.objects.clone();
        tokio::spawn(async move {
            if let Err(e) = FileStream(tx)
                .send_files(&reads, &objects, component_id)
                .await
            {
                tracing::error!(target: "forest_server::grpc::registry", "failed to send files: {e:#}");
            }
        });
        rx
    }
}

struct FileStream(mpsc::Sender<anyhow::Result<FileEvent>>);

impl FileStream {
    async fn send_files(
        self,
        reads: &RegistryReads,
        objects: &ObjectStore,
        component_id: Uuid,
    ) -> anyhow::Result<()> {
        let Some(component) = reads.file_component(component_id).await? else {
            return self.push_done().await;
        };
        let paths = reads.file_paths(component_id).await?;

        for path in paths {
            let s3_key = keys::component_file(
                &component.organisation,
                &component.name,
                &component.version,
                &path,
            );
            match objects.get(&s3_key).await {
                Ok(contents) => {
                    if let Err(e) = self.push_file(path, contents).await {
                        self.push_err(e).await?;
                        return Ok(());
                    }
                }
                Err(e) => {
                    tracing::warn!(target: "forest_server::services::component_aggregate", "failed to get file from S3: {path}: {e}");
                    self.push_err(e).await?;
                    return Ok(());
                }
            }
        }

        self.push_done().await
    }

    async fn push_err(&self, error: anyhow::Error) -> anyhow::Result<()> {
        self.0.clone().send(Err(error)).await?;
        Ok(())
    }

    async fn push_file(&self, path: String, contents: Vec<u8>) -> anyhow::Result<()> {
        self.0
            .clone()
            .send(Ok(FileEvent::File { path, contents }))
            .await?;
        Ok(())
    }

    async fn push_done(mut self) -> anyhow::Result<()> {
        self.0.send(Ok(FileEvent::Done)).await?;
        self.0.close_channel();
        Ok(())
    }
}
