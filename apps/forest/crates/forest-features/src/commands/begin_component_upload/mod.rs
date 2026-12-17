mod grpc;

use forest_domain::components::{BeginUpload, ComponentAggregate, VersionState, stream_key};
use forest_infrastructure::runtime::authorize::Authorizer;
use forest_persistence::projections::components::ComponentRows;
use forest_pipeline::{CommandPipeline, Outcome, handled};
use uuid::Uuid;

#[derive(Clone)]
pub struct BeginComponentUpload {
    pipeline: CommandPipeline,
    auth: Authorizer,
}

impl BeginComponentUpload {
    pub fn new(pipeline: CommandPipeline, auth: Authorizer) -> Self {
        Self { pipeline, auth }
    }

    pub async fn handle(
        &self,
        organisation: &str,
        name: &str,
        version: &str,
    ) -> anyhow::Result<Uuid> {
        let outcome = self
            .pipeline
            .record_in::<ComponentAggregate, _>(
                "begin_upload",
                &stream_key(organisation, name),
                Some(organisation),
                |root| {
                    handled(
                        BeginUpload {
                            organisation,
                            name,
                            version,
                            new_id: Uuid::now_v7,
                        },
                        root,
                    )
                },
                ComponentRows::Begin,
            )
            .await
            .map_err(super::component_pipeline_error)?;
        match outcome {
            Outcome::Refused(error) => Err(error),
            Outcome::Recorded(state) => match state.versions.get(version) {
                Some(VersionState::Uploading { upload_id, .. }) => Ok(*upload_id),
                _ => unreachable!("upload start sets the version to uploading"),
            },
            Outcome::Unchanged(_) => unreachable!("upload start always records or refuses"),
        }
    }
}
