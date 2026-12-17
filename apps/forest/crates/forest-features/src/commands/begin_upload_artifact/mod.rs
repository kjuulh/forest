mod grpc;

use std::time::SystemTime;

use forest_domain::{artifacts::StagingArtifactID, identity::Actor};
use forest_infrastructure::runtime::authorize::Authorizer;
use forest_persistence::repositories::artifacts::Artifacts;
use uuid::Uuid;

#[derive(Clone)]
pub struct BeginUploadArtifact {
    artifacts: Artifacts,
    auth: Authorizer,
}

impl BeginUploadArtifact {
    pub fn new(artifacts: Artifacts, auth: Authorizer) -> Self {
        Self { artifacts, auth }
    }

    pub async fn handle(&self, actor: &Actor) -> anyhow::Result<StagingArtifactID> {
        let id = StagingArtifactID::new(Uuid::new_v4(), SystemTime::now());
        self.artifacts
            .create_staging(id.id(), actor.actor_id(), actor.actor_type())
            .await?;
        Ok(id)
    }
}
