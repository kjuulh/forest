use bytes::Bytes;
use futures::{Stream, StreamExt};
use uuid::Uuid;

#[derive(Clone)]
pub struct ReleaseHealthEvents(async_nats::Client);

impl ReleaseHealthEvents {
    pub fn new(nats: async_nats::Client) -> Self {
        Self(nats)
    }

    pub async fn publish(
        &self,
        release_intent_id: Uuid,
        destination: &str,
        environment: &str,
        status: &str,
        message: &str,
    ) {
        let payload = serde_json::json!({
            "release_intent_id": release_intent_id.to_string(),
            "destination": destination,
            "environment": environment,
            "status": status,
            "message": message,
        });

        // The observation is already committed; a missed live update does not fail the write.
        let _ = self
            .0
            .publish(subject(release_intent_id), payload.to_string().into())
            .await;
    }

    pub async fn subscribe(
        &self,
        release_intent_id: Uuid,
    ) -> Result<impl Stream<Item = Bytes> + use<>, async_nats::SubscribeError> {
        let sub = self.0.subscribe(subject(release_intent_id)).await?;
        Ok(sub.map(|msg| msg.payload))
    }
}

fn subject(release_intent_id: Uuid) -> String {
    format!("forest.release.health.{release_intent_id}")
}
