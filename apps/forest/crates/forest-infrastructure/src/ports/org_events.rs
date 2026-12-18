//! The organisation event log: a row per resource change, plus a NATS nudge a reader can wake on.
//! A feature records one through this port; the adapter is the server's `EventBus`, so the write and
//! the nudge stay where they are.

use std::collections::BTreeMap;
use std::sync::Arc;

use futures::{Stream, StreamExt};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OrgEvent {
    pub organisation: String,
    pub project: String,
    pub resource_type: &'static str,
    pub action: &'static str,
    pub resource_id: String,
    pub metadata: BTreeMap<String, String>,
}

#[async_trait::async_trait]
pub trait OrgEventPort: Send + Sync {
    /// Record the event and nudge readers. A failure to record it is logged rather than raised, as
    /// the bus has always done: the write it describes has already committed.
    async fn emit(&self, event: OrgEvent);
}

#[derive(Clone)]
pub struct OrgEvents(Arc<dyn OrgEventPort>);

impl OrgEvents {
    pub fn new(port: impl OrgEventPort + 'static) -> Self {
        Self(Arc::new(port))
    }

    pub async fn emit(&self, event: OrgEvent) {
        self.0.emit(event).await;
    }
}

#[derive(Clone)]
pub struct OrgEventWake(async_nats::Client);

impl OrgEventWake {
    pub fn new(nats: async_nats::Client) -> Self {
        Self(nats)
    }

    pub async fn subscribe(
        &self,
        organisation: &str,
    ) -> Result<impl Stream<Item = ()> + use<>, async_nats::SubscribeError> {
        let sub = self.0.subscribe(wake_subject(organisation)).await?;
        Ok(sub.map(|_| ()))
    }
}

pub fn wake_subject(organisation: &str) -> String {
    format!("forest.events.{organisation}")
}
