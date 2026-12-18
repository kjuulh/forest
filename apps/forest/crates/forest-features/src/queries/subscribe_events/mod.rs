pub(super) mod grpc;

use std::{future::Future, time::Duration};

use forest_infrastructure::{ports::org_events::OrgEventWake, runtime::authorize::Authorizer};
use forest_persistence::repositories::org_event_log::{OrgEventFilter, OrgEventLog, OrgEventRow};
use futures::StreamExt;

#[derive(Clone)]
pub struct SubscribeEvents {
    feed: OrgEventFeed,
    auth: Authorizer,
}

impl SubscribeEvents {
    pub fn new(feed: OrgEventFeed, auth: Authorizer) -> Self {
        Self { feed, auth }
    }

    pub async fn handle(
        &self,
        filter: OrgEventFilter,
        since_sequence: i64,
    ) -> anyhow::Result<EventStream> {
        let replay = since_sequence > 0;
        let cursor = if replay {
            since_sequence
        } else {
            self.feed.log.max_sequence(&filter.organisation).await?
        };
        Ok(self.feed.stream(filter, cursor, replay))
    }
}

#[derive(Clone)]
pub struct OrgEventFeed {
    log: OrgEventLog,
    wake: OrgEventWake,
}

impl OrgEventFeed {
    pub fn new(log: OrgEventLog, wake: OrgEventWake) -> Self {
        Self { log, wake }
    }

    pub(super) fn stream(&self, filter: OrgEventFilter, cursor: i64, replay: bool) -> EventStream {
        EventStream {
            feed: self.clone(),
            filter,
            cursor,
            replay,
        }
    }
}

pub struct EventStream {
    feed: OrgEventFeed,
    filter: OrgEventFilter,
    cursor: i64,
    replay: bool,
}

impl EventStream {
    async fn run<F, E>(mut self, mut send: impl FnMut(OrgEventRow) -> F) -> anyhow::Result<()>
    where
        F: Future<Output = Result<(), E>>,
    {
        let mut wakes = self.feed.wake.subscribe(&self.filter.organisation).await?;
        let mut fallback = tokio::time::interval(Duration::from_secs(5));
        fallback.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);

        if self.replay && !self.forward_batch(1000, "catch-up", &mut send).await {
            return Ok(());
        }

        loop {
            tokio::select! {
                _ = wakes.next() => {}
                _ = fallback.tick() => {}
            }
            if !self.forward_batch(100, "org", &mut send).await {
                return Ok(());
            }
        }
    }

    async fn forward_batch<F, E>(
        &mut self,
        limit: i64,
        stage: &str,
        mut send: impl FnMut(OrgEventRow) -> F,
    ) -> bool
    where
        F: Future<Output = Result<(), E>>,
    {
        match self
            .feed
            .log
            .fetch_since(&self.filter, self.cursor, limit)
            .await
        {
            Ok(events) => {
                for event in events {
                    self.cursor = event.sequence;
                    if send(event).await.is_err() {
                        return false;
                    }
                }
            }
            Err(e) => {
                tracing::warn!(target: "forest_server::grpc::events", "failed to fetch {stage} events: {e:#}");
            }
        }
        true
    }
}
