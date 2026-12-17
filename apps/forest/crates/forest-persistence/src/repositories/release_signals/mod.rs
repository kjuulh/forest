mod error;
mod postgres;
mod records;

pub use error::ReleaseSignalsError;
pub use postgres::PgReleaseSignals;
pub use records::SignalRecord;

use std::sync::Arc;

use async_trait::async_trait;
use uuid::Uuid;

#[async_trait]
pub trait ReleaseSignalRepository: Send + Sync {
    async fn report(
        &self,
        release_intent_id: Uuid,
        release_id: Uuid,
        organisation: &str,
        project: &str,
        signal: &SignalRecord,
    ) -> Result<(), ReleaseSignalsError>;

    async fn list_for_intent(
        &self,
        release_intent_id: Uuid,
    ) -> Result<Vec<SignalRecord>, ReleaseSignalsError>;
}

#[derive(Clone)]
pub struct ReleaseSignals(Arc<dyn ReleaseSignalRepository>);

impl ReleaseSignals {
    pub fn new(repository: impl ReleaseSignalRepository + 'static) -> Self {
        Self(Arc::new(repository))
    }

    pub async fn report(
        &self,
        release_intent_id: Uuid,
        release_id: Uuid,
        organisation: &str,
        project: &str,
        signal: &SignalRecord,
    ) -> Result<(), ReleaseSignalsError> {
        self.0
            .report(release_intent_id, release_id, organisation, project, signal)
            .await
    }

    pub async fn list_for_intent(
        &self,
        release_intent_id: Uuid,
    ) -> Result<Vec<SignalRecord>, ReleaseSignalsError> {
        self.0.list_for_intent(release_intent_id).await
    }
}
