mod grpc;

use forest_domain::components::ComponentEvent;
use forest_domain::components::{ComponentAggregate, ComponentCommand, stream_key};
use forest_infrastructure::ports::cue_oci::publish_cue_module;
use forest_infrastructure::ports::object_store::{ObjectStore, keys};
use forest_infrastructure::runtime::authorize::Authorizer;
use forest_persistence::projections::components::ComponentRows;
use forest_persistence::repositories::registry_writes::RegistryWrites;
use forest_pipeline::{CommandPipeline, handled};
use uuid::Uuid;

#[derive(Clone)]
pub struct CommitComponentUpload {
    pipeline: CommandPipeline,
    registry: RegistryWrites,
    objects: ObjectStore,
    auth: Authorizer,
}

impl CommitComponentUpload {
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

    pub async fn handle(&self, upload_id: Uuid) -> anyhow::Result<()> {
        let info = self.registry.resolve_upload(upload_id).await?;
        let stream = stream_key(&info.organisation, &info.name);
        let require_manifest = self.registry.has_artifacts(upload_id).await;
        let mut published_version = None;
        super::component_recorded(
            self.pipeline
                .record_in::<ComponentAggregate, _>(
                    "commit_upload",
                    &stream,
                    Some(&info.organisation),
                    |root| {
                        let events = handled(
                            ComponentCommand::PublishVersion {
                                upload_id,
                                require_manifest,
                            },
                            root,
                        )?;
                        if let [ComponentEvent::VersionPublished { version, .. }] =
                            events.as_slice()
                        {
                            published_version = Some(version.clone());
                        }
                        Ok(events)
                    },
                    ComponentRows::Commit {
                        organisation: info.organisation.clone(),
                        name: info.name.clone(),
                    },
                )
                .await,
        )?;
        let version = published_version.expect("publication always records a version or refuses");

        let cue_files = self.get_cue_files(upload_id).await?;
        if !cue_files.is_empty()
            && let Err(e) = publish_cue_module(
                &self.objects,
                &info.organisation,
                &info.name,
                &version,
                &cue_files,
            )
            .await
        {
            tracing::warn!(target: "forest_server::services::component_aggregate", "failed to publish CUE module as OCI artifact: {e:#}");
        }
        Ok(())
    }

    async fn get_cue_files(&self, component_id: Uuid) -> anyhow::Result<Vec<(String, Vec<u8>)>> {
        let mut files = Vec::new();
        for path in self.registry.cue_paths(component_id).await? {
            // Resolve per file: publication can race with a concurrent catalogue change.
            if let Some(component) = self.registry.cue_component(component_id).await? {
                let s3_key = keys::component_file(
                    &component.organisation,
                    &component.name,
                    &component.version,
                    &path,
                );
                if let Ok(content) = self.objects.get(&s3_key).await {
                    files.push((path, content));
                }
            }
        }
        Ok(files)
    }
}
