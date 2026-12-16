use std::future::Future;
use std::time::Duration;

use tokio_util::sync::CancellationToken;

use crate::forest_client::{
    FOREST_CALL_DEADLINE, GrpcForestClient, bearer_request, service_request,
};

const MAX_RECONNECT: Duration = Duration::from_secs(60);
const STABLE_STREAM: Duration = Duration::from_secs(60);

/// A durable Forest subscription Forage owns in each organisation it serves:
/// selected resource types, no other filter.
pub(crate) struct DurableSubscription {
    pub name: &'static str,
    pub resource_types: &'static [&'static str],
    /// Whether a newly created subscription skips the organisation's history.
    pub from_latest: bool,
}

impl DurableSubscription {
    pub(crate) fn is_ours(&self, sub: &forage_grpc::EventSubscription) -> bool {
        sub.status == "active"
            && sub.resource_types == self.resource_types
            && sub.actions.is_empty()
            && sub.projects.is_empty()
    }

    /// Repairing an existing subscription keeps its cursor, so nothing it has
    /// not acknowledged is lost.
    pub(crate) async fn ensure(
        &self,
        grpc: &GrpcForestClient,
        token: &str,
        organisation: &str,
    ) -> Result<(), String> {
        let mut client = grpc.event_subscription_client();
        let existing = client
            .list_event_subscriptions(service_request(
                token,
                forage_grpc::ListEventSubscriptionsRequest {
                    organisation: organisation.to_string(),
                },
            )?)
            .await
            .map_err(|e| format!("list event subscriptions: {}", e.message()))?
            .into_inner();
        match existing.subscriptions.iter().find(|s| s.name == self.name) {
            Some(sub) if self.is_ours(sub) => Ok(()),
            Some(_) => {
                client
                    .update_event_subscription(service_request(
                        token,
                        forage_grpc::UpdateEventSubscriptionRequest {
                            organisation: organisation.to_string(),
                            name: self.name.into(),
                            status: Some("active".into()),
                            update_filters: true,
                            resource_types: self
                                .resource_types
                                .iter()
                                .map(|s| (*s).into())
                                .collect(),
                            actions: Vec::new(),
                            projects: Vec::new(),
                        },
                    )?)
                    .await
                    .map_err(|e| format!("repair event subscription: {}", e.message()))?;
                tracing::warn!(org = %organisation, subscription = self.name, "repaired a durable subscription's filters or status");
                Ok(())
            }
            None => {
                client
                    .create_event_subscription(service_request(
                        token,
                        forage_grpc::CreateEventSubscriptionRequest {
                            organisation: organisation.to_string(),
                            name: self.name.into(),
                            resource_types: self
                                .resource_types
                                .iter()
                                .map(|s| (*s).into())
                                .collect(),
                            actions: Vec::new(),
                            projects: Vec::new(),
                            from_latest: self.from_latest,
                        },
                    )?)
                    .await
                    .map_err(|e| format!("create event subscription: {}", e.message()))?;
                tracing::info!(org = %organisation, subscription = self.name, "created durable subscription");
                Ok(())
            }
        }
    }

    /// Hands each event of the selected resource types to `handle` and
    /// acknowledges it once `handle` succeeds. An `Err` from `handle` ends the
    /// stream unacknowledged, so the event is delivered again.
    pub(crate) async fn consume<F, Fut>(
        &self,
        grpc: &GrpcForestClient,
        token: &str,
        organisation: &str,
        mut handle: F,
    ) -> Result<(), String>
    where
        F: FnMut(forage_grpc::OrgEvent) -> Fut,
        Fut: Future<Output = Result<(), String>>,
    {
        use futures_util::StreamExt;

        self.ensure(grpc, token, organisation).await?;
        let mut events = grpc.event_client();
        let subscribe = events.subscribe_durable(bearer_request(
            token,
            forage_grpc::SubscribeDurableRequest {
                organisation: organisation.to_string(),
                subscription_name: self.name.into(),
            },
        )?);
        let mut stream = tokio::time::timeout(FOREST_CALL_DEADLINE, subscribe)
            .await
            .map_err(|_| "subscribe: timed out connecting".to_string())?
            .map_err(|e| format!("subscribe: {}", e.message()))?
            .into_inner();
        tracing::info!(org = %organisation, subscription = self.name, "consuming durable subscription");

        while let Some(item) = stream.next().await {
            let event = item.map_err(|e| format!("stream: {}", e.message()))?;
            let sequence = event.sequence;
            if self.resource_types.contains(&event.resource_type.as_str()) {
                handle(event).await?;
            }
            events
                .acknowledge_events(service_request(
                    token,
                    forage_grpc::AcknowledgeEventsRequest {
                        organisation: organisation.to_string(),
                        subscription_name: self.name.into(),
                        sequence,
                    },
                )?)
                .await
                .map_err(|e| format!("acknowledge: {}", e.message()))?;
        }
        Ok(())
    }
}

/// Runs `attempt` until cancelled. A stream that ran for a while and then
/// dropped (every forest-server redeploy) reconnects at once; one still
/// failing backs off up to a minute.
pub(crate) async fn run_reconnecting<F, Fut>(
    organisation: &str,
    subscription: &str,
    cancel: CancellationToken,
    mut attempt: F,
) where
    F: FnMut() -> Fut,
    Fut: Future<Output = Result<(), String>>,
{
    let mut backoff = Duration::from_secs(1);
    loop {
        let started = std::time::Instant::now();
        tokio::select! {
            _ = cancel.cancelled() => return,
            result = attempt() => {
                if let Err(e) = result {
                    tracing::warn!(org = %organisation, subscription, error = %e, backoff_secs = backoff.as_secs(), "durable subscription failed, reconnecting");
                }
            }
        }
        if started.elapsed() > STABLE_STREAM {
            backoff = Duration::from_secs(1);
        }
        tokio::select! {
            _ = cancel.cancelled() => return,
            _ = tokio::time::sleep(backoff) => {}
        }
        backoff = (backoff * 2).min(MAX_RECONNECT);
    }
}
