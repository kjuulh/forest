mod grpc;

use forest_infrastructure::ports::release_signal_notify::ReleaseSignalNotify;
use forest_infrastructure::runtime::authorize::Authorizer;
use forest_persistence::repositories::release_signals::{
    ReleaseSignals, ReleaseSignalsError, SignalRecord,
};
use uuid::Uuid;

#[derive(Clone)]
pub struct ReportSignal {
    signals: ReleaseSignals,
    notify: ReleaseSignalNotify,
    auth: Authorizer,
}

impl ReportSignal {
    pub fn new(signals: ReleaseSignals, notify: ReleaseSignalNotify, auth: Authorizer) -> Self {
        Self {
            signals,
            notify,
            auth,
        }
    }

    pub async fn handle(
        &self,
        release_intent_id: Uuid,
        release_id: Uuid,
        organisation: &str,
        project: &str,
        signal: &SignalRecord,
    ) -> Result<(), ReleaseSignalsError> {
        self.signals
            .report(release_intent_id, release_id, organisation, project, signal)
            .await?;

        self.notify
            .signal_reported(
                release_intent_id,
                &signal.destination_name,
                &signal.environment,
                &signal.name,
                &signal.status,
                &signal.detail,
            )
            .await;
        self.notify.request_evaluation(release_intent_id).await;

        Ok(())
    }
}
