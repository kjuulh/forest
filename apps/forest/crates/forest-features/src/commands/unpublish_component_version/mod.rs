mod grpc;

use forest_domain::components::{ComponentAggregate, ComponentCommand, stream_key};
use forest_infrastructure::runtime::authorize::Authorizer;
use forest_persistence::projections::components::ComponentRows;
use forest_pipeline::{CommandPipeline, handled};

#[derive(Clone)]
pub struct UnpublishComponentVersion {
    pipeline: CommandPipeline,
    auth: Authorizer,
}

impl UnpublishComponentVersion {
    pub fn new(pipeline: CommandPipeline, auth: Authorizer) -> Self {
        Self { pipeline, auth }
    }

    pub async fn handle(
        &self,
        organisation: &str,
        name: &str,
        version: &str,
        actor: &str,
        reason: Option<&str>,
    ) -> anyhow::Result<bool> {
        super::component_recorded(
            self.pipeline
                .record_in::<ComponentAggregate, _>(
                    "unpublish_version",
                    &stream_key(organisation, name),
                    Some(organisation),
                    |root| {
                        let reason = reason.map(|r| if r.len() > 1024 { &r[..1024] } else { r });
                        handled(
                            ComponentCommand::UnpublishVersion {
                                version,
                                actor,
                                reason,
                            },
                            root,
                        )
                    },
                    ComponentRows::Unpublish {
                        organisation: organisation.into(),
                        name: name.into(),
                    },
                )
                .await,
        )
    }
}
