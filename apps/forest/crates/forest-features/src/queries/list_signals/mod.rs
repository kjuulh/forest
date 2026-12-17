mod grpc;

use forest_infrastructure::runtime::authorize::Authorizer;
use forest_persistence::repositories::release_signals::{
    ReleaseSignals, ReleaseSignalsError, SignalRecord,
};
use uuid::Uuid;

#[derive(Clone)]
pub struct ListSignals {
    signals: ReleaseSignals,
    auth: Authorizer,
}

impl ListSignals {
    pub fn new(signals: ReleaseSignals, auth: Authorizer) -> Self {
        Self { signals, auth }
    }

    pub async fn handle(
        &self,
        release_intent_id: Uuid,
    ) -> Result<Vec<SignalRecord>, ReleaseSignalsError> {
        self.signals.list_for_intent(release_intent_id).await
    }
}
