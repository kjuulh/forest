mod grpc;

use forest_infrastructure::{
    ports::release_health_events::ReleaseHealthEvents, runtime::authorize::Authorizer,
};
use forest_persistence::repositories::release_health::{
    HealthTarget, Observation, ReleaseHealth, ReleaseHealthError,
};

#[derive(Clone)]
pub struct ReportHealth {
    recorder: RecordReleaseHealth,
    auth: Authorizer,
}

impl ReportHealth {
    pub fn new(recorder: RecordReleaseHealth, auth: Authorizer) -> Self {
        Self { recorder, auth }
    }

    pub async fn handle(
        &self,
        target: &HealthTarget<'_>,
        observation: &Observation,
    ) -> Result<(), ReleaseHealthError> {
        self.recorder.record(target, observation).await
    }
}

#[derive(Clone)]
pub struct RecordReleaseHealth {
    health: ReleaseHealth,
    events: ReleaseHealthEvents,
}

impl RecordReleaseHealth {
    pub fn new(health: ReleaseHealth, events: ReleaseHealthEvents) -> Self {
        Self { health, events }
    }

    async fn record(
        &self,
        target: &HealthTarget<'_>,
        observation: &Observation,
    ) -> Result<(), ReleaseHealthError> {
        self.health.upsert_observation(target, observation).await?;
        self.events
            .publish(
                target.release_intent_id,
                target.destination_name,
                target.environment,
                observation.status,
                &observation.message,
            )
            .await;
        Ok(())
    }

    pub async fn seed_pending(&self, target: &HealthTarget<'_>) -> Result<(), ReleaseHealthError> {
        let observed_at = chrono::Utc::now();
        let status = "PENDING";
        let message = "waiting for health agent to report";
        let json = serde_json::json!({
            "resources": [],
            "observed_at": observed_at.to_rfc3339(),
            "status": status,
            "message": message,
        });
        self.record(
            target,
            &Observation {
                json,
                status,
                message: message.into(),
                observed_at,
            },
        )
        .await
    }
}
