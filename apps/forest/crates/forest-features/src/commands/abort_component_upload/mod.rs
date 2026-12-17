mod grpc;

use forest_domain::components::{ComponentAggregate, ComponentCommand, stream_key};
use forest_infrastructure::runtime::authorize::Authorizer;
use forest_persistence::projections::components::ComponentRows;
use forest_persistence::repositories::registry_writes::RegistryWrites;
use forest_pipeline::{CommandPipeline, handled};
use uuid::Uuid;

#[derive(Clone)]
pub struct AbortComponentUpload {
    pipeline: CommandPipeline,
    registry: RegistryWrites,
    auth: Authorizer,
}

impl AbortComponentUpload {
    pub fn new(pipeline: CommandPipeline, registry: RegistryWrites, auth: Authorizer) -> Self {
        Self {
            pipeline,
            registry,
            auth,
        }
    }

    pub async fn handle(&self, upload_id: Uuid, reason: &str) -> anyhow::Result<()> {
        let Ok(info) = self.registry.resolve_upload(upload_id).await else {
            return Ok(());
        };
        super::component_recorded(
            self.pipeline
                .record_in::<ComponentAggregate, _>(
                    "abort_upload",
                    &stream_key(&info.organisation, &info.name),
                    Some(&info.organisation),
                    |root| {
                        let reason = if reason.len() > 256 {
                            &reason[..256]
                        } else {
                            reason
                        };
                        handled(ComponentCommand::AbortUpload { upload_id, reason }, root)
                    },
                    ComponentRows::Abort,
                )
                .await,
        )?;
        Ok(())
    }
}
