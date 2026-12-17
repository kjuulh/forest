mod grpc;

use anyhow::Context;
use forest_domain::components::{ComponentAggregate, ComponentCommand, stream_key};
use forest_infrastructure::ports::object_store::{ObjectStore, keys};
use forest_persistence::projections::components::ComponentRows;
use forest_persistence::repositories::registry_writes::RegistryWrites;
use forest_pipeline::{CommandPipeline, handled};
use uuid::Uuid;

use forest_infrastructure::runtime::authorize::Authorizer;

#[derive(Clone)]
pub struct UploadComponentFile {
    pipeline: CommandPipeline,
    registry: RegistryWrites,
    objects: ObjectStore,
    auth: Authorizer,
}

impl UploadComponentFile {
    pub fn new(
        pipeline: CommandPipeline,
        registry: RegistryWrites,
        objects: ObjectStore,
        auth: Authorizer,
    ) -> Self {
        Self {
            pipeline,
            registry,
            objects,
            auth,
        }
    }

    pub async fn handle(
        &self,
        upload_id: Uuid,
        file_path: &str,
        file_content: &[u8],
    ) -> anyhow::Result<()> {
        let info = self.registry.resolve_upload(upload_id).await?;
        let stream = stream_key(&info.organisation, &info.name);
        let root = self
            .pipeline
            .store()
            .load_or_default::<ComponentAggregate>(&stream)
            .await?;
        let events = handled(
            ComponentCommand::UploadFile {
                upload_id,
                file_path,
            },
            &root,
        )?;

        let version = self.registry.staging_version(upload_id).await?;
        let s3_key = keys::component_file(&info.organisation, &info.name, &version, file_path);
        self.objects
            .put(&s3_key, file_content)
            .await
            .context("store component file in S3")?;

        let db_result = super::component_recorded(
            self.pipeline
                .record_loaded_in(
                    "upload_file",
                    &stream,
                    Some(&info.organisation),
                    root.state,
                    root.version,
                    Ok(events),
                    ComponentRows::File,
                )
                .await,
        );
        super::finish_component_object(db_result, &self.objects, &s3_key).await?;
        Ok(())
    }
}
