mod grpc;

use forest_domain::components::manifest;
use forest_domain::components::{ComponentAggregate, ComponentCommand, stream_key};
use forest_infrastructure::runtime::authorize::Authorizer;
use forest_persistence::projections::components::ComponentRows;
use forest_persistence::repositories::registry_writes::RegistryWrites;
use forest_pipeline::{CommandPipeline, handled};
use uuid::Uuid;

#[derive(Clone)]
pub struct PublishComponentManifest {
    pipeline: CommandPipeline,
    registry: RegistryWrites,
    auth: Authorizer,
}

impl PublishComponentManifest {
    pub fn new(pipeline: CommandPipeline, registry: RegistryWrites, auth: Authorizer) -> Self {
        Self {
            pipeline,
            registry,
            auth,
        }
    }

    pub async fn handle(&self, upload_id: Uuid, manifest_json: String) -> anyhow::Result<()> {
        let info = self.registry.resolve_upload(upload_id).await?;
        let shape = manifest::shape(&manifest_json)?;
        let stream = stream_key(&info.organisation, &info.name);
        let root = self
            .pipeline
            .store()
            .load_or_default::<ComponentAggregate>(&stream)
            .await?;
        let events = handled(ComponentCommand::RecordManifest { upload_id }, &root)?;
        let hash = manifest::hash(&manifest_json)?;

        super::component_recorded(
            self.pipeline
                .record_loaded_in(
                    "publish_manifest",
                    &stream,
                    Some(&info.organisation),
                    root.state,
                    root.version,
                    Ok(events),
                    ComponentRows::Manifest {
                        json: manifest_json,
                        hash,
                        shape,
                    },
                )
                .await,
        )?;
        Ok(())
    }
}
