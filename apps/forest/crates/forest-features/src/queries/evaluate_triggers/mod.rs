//! The read the annotation path takes: which of a project's triggers match this release.
//!
//! No `grpc.rs`: release annotate is its only caller, and it has already resolved the project and
//! authorised the request.

use forest_domain::triggers::{AnnotationMatchData, TriggerMatch};
use forest_persistence::repositories::triggers::Triggers;
use uuid::Uuid;

#[derive(Clone)]
pub struct EvaluateTriggers {
    triggers: Triggers,
}

impl EvaluateTriggers {
    pub fn new(triggers: Triggers) -> Self {
        Self { triggers }
    }

    pub async fn handle(
        &self,
        project_id: &Uuid,
        data: &AnnotationMatchData,
    ) -> anyhow::Result<Vec<TriggerMatch>> {
        self.triggers.evaluate(project_id, data).await
    }
}
