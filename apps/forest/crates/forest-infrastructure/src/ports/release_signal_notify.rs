//! The fan-out after a release signal is recorded. Both publishes are best-effort, as they always
//! were on the release path: a subscriber re-reads the store, and the coordinator re-evaluates the
//! intent on its next wake, so a lost nudge only delays convergence.

use std::sync::Arc;

use async_trait::async_trait;
use uuid::Uuid;

#[async_trait]
pub trait ReleaseSignalNotifyPort: Send + Sync {
    async fn signal_reported(
        &self,
        release_intent_id: Uuid,
        destination: &str,
        environment: &str,
        name: &str,
        status: &str,
        detail: &str,
    );

    async fn request_evaluation(&self, release_intent_id: Uuid);
}

#[derive(Clone)]
pub struct ReleaseSignalNotify(Arc<dyn ReleaseSignalNotifyPort>);

impl ReleaseSignalNotify {
    pub fn new(port: impl ReleaseSignalNotifyPort + 'static) -> Self {
        Self(Arc::new(port))
    }

    pub async fn signal_reported(
        &self,
        release_intent_id: Uuid,
        destination: &str,
        environment: &str,
        name: &str,
        status: &str,
        detail: &str,
    ) {
        self.0
            .signal_reported(
                release_intent_id,
                destination,
                environment,
                name,
                status,
                detail,
            )
            .await;
    }

    pub async fn request_evaluation(&self, release_intent_id: Uuid) {
        self.0.request_evaluation(release_intent_id).await;
    }
}

pub struct NatsReleaseSignalNotify {
    nats: async_nats::Client,
}

impl NatsReleaseSignalNotify {
    pub fn new(nats: async_nats::Client) -> Self {
        Self { nats }
    }
}

#[async_trait]
impl ReleaseSignalNotifyPort for NatsReleaseSignalNotify {
    async fn signal_reported(
        &self,
        release_intent_id: Uuid,
        destination: &str,
        environment: &str,
        name: &str,
        status: &str,
        detail: &str,
    ) {
        let subject = format!("forest.release.signal.{release_intent_id}");
        let payload = serde_json::json!({
            "release_intent_id": release_intent_id.to_string(),
            "destination": destination,
            "environment": environment,
            "name": name,
            "status": status,
            "detail": detail,
        });

        let _ = self.nats.publish(subject, payload.to_string().into()).await;
    }

    async fn request_evaluation(&self, release_intent_id: Uuid) {
        let _ = self
            .nats
            .publish(
                "forest.intent.evaluate",
                release_intent_id.to_string().into(),
            )
            .await;
    }
}
