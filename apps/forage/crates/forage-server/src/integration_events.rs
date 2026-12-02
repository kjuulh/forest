use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::time::Duration;

use chrono::Utc;
use forage_core::integrations::event_sink::delivery::{
    AttemptOutcome, ClaimedDelivery, EventDelivery, EventDeliveryStore, MAX_CLAIMS, attempt_result,
    classify_response, classify_transport_error,
};
use forage_core::integrations::event_sink::secrets::{SecretError, SecretResolver};
use forage_core::integrations::event_sink::{
    DURABLE_SUBSCRIPTION, EVENT_RESOURCE_TYPE, IntegrationEventRecord, IntegrationEventSource,
    SinkKind, SinkRegistry, mapping, matching_integrations, otlp,
};
use forage_core::integrations::{
    IntegrationConfig, IntegrationError, IntegrationStore, IntegrationType,
};
use notmad::{Component, ComponentInfo, MadError};
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;

use crate::forest_client::{
    FOREST_CALL_DEADLINE, GrpcForestClient, bearer_request, service_request,
};

const SEND_TIMEOUT: Duration = Duration::from_secs(10);
const CLAIM_BATCH: usize = 10;
const CLAIM_LEASE: Duration = Duration::from_secs(SEND_TIMEOUT.as_secs() * CLAIM_BATCH as u64 + 60);
const POLL_INTERVAL: Duration = Duration::from_secs(5);
const RECONCILE_INTERVAL: Duration = Duration::from_secs(60);
const MAX_RECONNECT: Duration = Duration::from_secs(60);
const RETENTION_INTERVAL: Duration = Duration::from_secs(60 * 60);

pub struct ForestIntegrationEvents {
    pub grpc: Arc<GrpcForestClient>,
    pub service_token: String,
}

#[async_trait::async_trait]
impl IntegrationEventSource for ForestIntegrationEvents {
    async fn recent_events(
        &self,
        organisation: &str,
        limit: i32,
    ) -> Result<Vec<IntegrationEventRecord>, String> {
        let req = service_request(
            &self.service_token,
            forage_grpc::ListIntegrationEventsRequest {
                organisation: organisation.to_string(),
                project: String::new(),
                limit,
            },
        )?;
        let resp = self
            .grpc
            .event_client()
            .list_integration_events(req)
            .await
            .map_err(|e| format!("list integration events: {}", e.message()))?;
        Ok(resp
            .into_inner()
            .events
            .into_iter()
            .filter_map(|e| {
                let payload = serde_json::from_str(&e.payload).ok()?;
                IntegrationEventRecord::from_payload(payload).ok()
            })
            .collect())
    }
}

#[derive(Debug, PartialEq, Eq)]
pub enum Ingested {
    Enqueued(usize),
    Ignored,
}

pub async fn ingest_org_event(
    store: &dyn IntegrationStore,
    deliveries: &dyn EventDeliveryStore,
    organisation: &str,
    metadata: &HashMap<String, String>,
) -> Result<Ingested, String> {
    let event = match IntegrationEventRecord::from_org_event_metadata(metadata) {
        Ok(Some(event)) => event,
        Ok(None) => {
            tracing::warn!(org = %organisation, schema = ?metadata.get("schema"), "ignoring integration event with an unknown schema");
            return Ok(Ingested::Ignored);
        }
        Err(e) => {
            tracing::warn!(org = %organisation, error = %e, "ignoring malformed integration event");
            return Ok(Ingested::Ignored);
        }
    };
    if event.organisation != organisation {
        tracing::warn!(org = %organisation, event_org = %event.organisation, event = %event.id, "ignoring integration event for another organisation");
        return Ok(Ingested::Ignored);
    }
    let integrations = store
        .list_integrations(organisation)
        .await
        .map_err(|e| format!("list integrations: {e}"))?;
    let targets = matching_integrations(&integrations, &event);
    if targets.is_empty() {
        return Ok(Ingested::Enqueued(0));
    }
    let n = deliveries
        .enqueue(&event, &targets)
        .await
        .map_err(|e| format!("enqueue deliveries: {e}"))?;
    tracing::info!(org = %organisation, event = %event.id, event_type = %event.event_type, enqueued = n, "integration event enqueued");
    Ok(Ingested::Enqueued(n))
}

pub struct IntegrationEventIngester {
    pub grpc: Arc<GrpcForestClient>,
    pub service_token: String,
    pub store: Arc<dyn IntegrationStore>,
    pub deliveries: Arc<dyn EventDeliveryStore>,
}

impl Component for IntegrationEventIngester {
    fn info(&self) -> ComponentInfo {
        "forage/integration-event-ingester".into()
    }

    async fn run(&self, cancellation_token: CancellationToken) -> Result<(), MadError> {
        let mut running: HashMap<String, JoinHandle<()>> = HashMap::new();
        let mut tick = tokio::time::interval(RECONCILE_INTERVAL);
        loop {
            tokio::select! {
                _ = cancellation_token.cancelled() => break,
                _ = tick.tick() => {}
            }
            let wanted = match self.organisations_with_sinks().await {
                Ok(orgs) => orgs,
                Err(e) => {
                    tracing::warn!(error = %e, "listing organisations with event sinks failed");
                    continue;
                }
            };
            running.retain(|org, handle| {
                let keep = wanted.contains(org) && !handle.is_finished();
                if !keep {
                    handle.abort();
                }
                keep
            });
            for org in wanted {
                if running.contains_key(&org) {
                    continue;
                }
                let worker = OrgIngest {
                    grpc: self.grpc.clone(),
                    service_token: self.service_token.clone(),
                    store: self.store.clone(),
                    deliveries: self.deliveries.clone(),
                    organisation: org.clone(),
                };
                let token = cancellation_token.child_token();
                running.insert(org, tokio::spawn(async move { worker.run(token).await }));
            }
        }
        for (_, handle) in running {
            handle.abort();
        }
        Ok(())
    }
}

impl IntegrationEventIngester {
    async fn organisations_with_sinks(&self) -> Result<HashSet<String>, String> {
        let integrations = self
            .store
            .list_integrations_of_type(IntegrationType::EventSink)
            .await
            .map_err(|e| e.to_string())?;
        Ok(integrations
            .into_iter()
            .filter(|i| i.enabled)
            .map(|i| i.organisation)
            .collect())
    }
}

struct OrgIngest {
    grpc: Arc<GrpcForestClient>,
    service_token: String,
    store: Arc<dyn IntegrationStore>,
    deliveries: Arc<dyn EventDeliveryStore>,
    organisation: String,
}

/// The durable subscription forage relies on: active, every integration
/// event, no other filter.
pub(crate) fn subscription_is_ours(sub: &forage_grpc::EventSubscription) -> bool {
    sub.status == "active"
        && sub.resource_types == [EVENT_RESOURCE_TYPE]
        && sub.actions.is_empty()
        && sub.projects.is_empty()
}

impl OrgIngest {
    async fn run(&self, cancel: CancellationToken) {
        let mut backoff = Duration::from_secs(1);
        loop {
            let started = std::time::Instant::now();
            tokio::select! {
                _ = cancel.cancelled() => return,
                result = self.consume() => {
                    if let Err(e) = result {
                        tracing::warn!(org = %self.organisation, error = %e, backoff_secs = backoff.as_secs(), "integration event stream failed, reconnecting");
                    }
                }
            }
            if started.elapsed() > RECONCILE_INTERVAL {
                backoff = Duration::from_secs(1);
            }
            tokio::select! {
                _ = cancel.cancelled() => return,
                _ = tokio::time::sleep(backoff) => {}
            }
            backoff = (backoff * 2).min(MAX_RECONNECT);
        }
    }

    async fn ensure_subscription(&self) -> Result<(), String> {
        let mut client = self.grpc.event_subscription_client();
        let existing = client
            .list_event_subscriptions(service_request(
                &self.service_token,
                forage_grpc::ListEventSubscriptionsRequest {
                    organisation: self.organisation.clone(),
                },
            )?)
            .await
            .map_err(|e| format!("list event subscriptions: {}", e.message()))?
            .into_inner();
        match existing
            .subscriptions
            .iter()
            .find(|s| s.name == DURABLE_SUBSCRIPTION)
        {
            Some(sub) if subscription_is_ours(sub) => Ok(()),
            Some(_) => {
                client
                    .update_event_subscription(service_request(
                        &self.service_token,
                        forage_grpc::UpdateEventSubscriptionRequest {
                            organisation: self.organisation.clone(),
                            name: DURABLE_SUBSCRIPTION.into(),
                            status: Some("active".into()),
                            update_filters: true,
                            resource_types: vec![EVENT_RESOURCE_TYPE.into()],
                            actions: Vec::new(),
                            projects: Vec::new(),
                        },
                    )?)
                    .await
                    .map_err(|e| format!("repair event subscription: {}", e.message()))?;
                tracing::warn!(org = %self.organisation, "repaired the durable integration event subscription's filters or status");
                Ok(())
            }
            None => {
                client
                    .create_event_subscription(service_request(
                        &self.service_token,
                        forage_grpc::CreateEventSubscriptionRequest {
                            organisation: self.organisation.clone(),
                            name: DURABLE_SUBSCRIPTION.into(),
                            resource_types: vec![EVENT_RESOURCE_TYPE.into()],
                            actions: Vec::new(),
                            projects: Vec::new(),
                        },
                    )?)
                    .await
                    .map_err(|e| format!("create event subscription: {}", e.message()))?;
                tracing::info!(org = %self.organisation, "created durable integration event subscription");
                Ok(())
            }
        }
    }

    async fn consume(&self) -> Result<(), String> {
        use futures_util::StreamExt;

        self.ensure_subscription().await?;
        let mut events = self.grpc.event_client();
        let subscribe = events.subscribe_durable(bearer_request(
            &self.service_token,
            forage_grpc::SubscribeDurableRequest {
                organisation: self.organisation.clone(),
                subscription_name: DURABLE_SUBSCRIPTION.into(),
            },
        )?);
        let mut stream = tokio::time::timeout(FOREST_CALL_DEADLINE, subscribe)
            .await
            .map_err(|_| "subscribe: timed out connecting".to_string())?
            .map_err(|e| format!("subscribe: {}", e.message()))?
            .into_inner();
        tracing::info!(org = %self.organisation, "consuming integration events");

        while let Some(item) = stream.next().await {
            let event = item.map_err(|e| format!("stream: {}", e.message()))?;
            if event.resource_type == EVENT_RESOURCE_TYPE {
                ingest_org_event(
                    self.store.as_ref(),
                    self.deliveries.as_ref(),
                    &self.organisation,
                    &event.metadata,
                )
                .await?;
            }
            events
                .acknowledge_events(service_request(
                    &self.service_token,
                    forage_grpc::AcknowledgeEventsRequest {
                        organisation: self.organisation.clone(),
                        subscription_name: DURABLE_SUBSCRIPTION.into(),
                        sequence: event.sequence,
                    },
                )?)
                .await
                .map_err(|e| format!("acknowledge: {}", e.message()))?;
        }
        Ok(())
    }
}

pub struct EventDeliveryWorker {
    pub store: Arc<dyn IntegrationStore>,
    pub deliveries: Arc<dyn EventDeliveryStore>,
    pub sinks: Arc<SinkRegistry>,
    pub secrets: Arc<dyn SecretResolver>,
    pub http: reqwest::Client,
}

impl Component for EventDeliveryWorker {
    fn info(&self) -> ComponentInfo {
        "forage/event-delivery-worker".into()
    }

    async fn run(&self, cancellation_token: CancellationToken) -> Result<(), MadError> {
        let mut tick = tokio::time::interval(POLL_INTERVAL);
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            tokio::select! {
                _ = cancellation_token.cancelled() => break,
                _ = tick.tick() => {}
            }
            if let Err(e) = self.run_once().await {
                tracing::warn!(error = %e, "event delivery pass failed");
            }
        }
        Ok(())
    }
}

/// Drops terminal deliveries older than `retention` from the read model. The
/// delivery event streams themselves are kept.
pub struct EventDeliveryRetention {
    pub deliveries: Arc<dyn EventDeliveryStore>,
    pub retention: Duration,
}

impl Component for EventDeliveryRetention {
    fn info(&self) -> ComponentInfo {
        "forage/event-delivery-retention".into()
    }

    async fn run(&self, cancellation_token: CancellationToken) -> Result<(), MadError> {
        let mut tick = tokio::time::interval(RETENTION_INTERVAL);
        loop {
            tokio::select! {
                _ = cancellation_token.cancelled() => break,
                _ = tick.tick() => {}
            }
            match self.deliveries.prune_terminal(self.retention).await {
                Ok(0) => {}
                Ok(n) => tracing::info!(pruned = n, "pruned old event deliveries"),
                Err(e) => tracing::warn!(error = %e, "pruning event deliveries failed"),
            }
        }
        Ok(())
    }
}

pub fn credential_purpose(integration_id: &str, delivery_id: &str, is_test: bool) -> String {
    let kind = if is_test { "test-delivery" } else { "delivery" };
    format!("integration:{integration_id}/{kind}:{delivery_id}")
}

pub fn delivery_http_client() -> reqwest::Client {
    reqwest::Client::builder()
        .timeout(SEND_TIMEOUT)
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .expect("static reqwest configuration")
}

impl EventDeliveryWorker {
    pub async fn run_once(&self) -> Result<usize, String> {
        let claimed = self
            .deliveries
            .claim_due(CLAIM_BATCH, CLAIM_LEASE)
            .await
            .map_err(|e| e.to_string())?;
        let n = claimed.len();
        for claim in claimed {
            let outcome = if claim.attempt > MAX_CLAIMS {
                AttemptOutcome::Failed {
                    status: None,
                    error: format!("gave up after {MAX_CLAIMS} attempts without an outcome"),
                }
            } else {
                self.attempt(&claim.delivery).await
            };
            self.record(&claim, &outcome).await;
        }
        Ok(n)
    }

    async fn record(&self, claim: &ClaimedDelivery, outcome: &AttemptOutcome) {
        let delivery = &claim.delivery;
        let now = Utc::now();
        let result = attempt_result(
            delivery.first_attempt_at.unwrap_or(now),
            claim.attempt,
            outcome,
            now,
            rand::random::<f64>(),
        );
        tracing::info!(
            delivery = %delivery.id,
            integration = %delivery.integration_id,
            event = %delivery.event_id,
            attempt = claim.attempt,
            result = ?std::mem::discriminant(&result),
            "event delivery attempt"
        );
        match self.deliveries.record_attempt(claim, result, now).await {
            Ok(true) => {}
            Ok(false) => {
                tracing::warn!(delivery = %delivery.id, "another worker took over this delivery's lease; its outcome was not recorded")
            }
            Err(e) => {
                tracing::error!(delivery = %delivery.id, error = %e, "recording delivery attempt failed")
            }
        }
    }

    async fn attempt(&self, delivery: &EventDelivery) -> AttemptOutcome {
        let failed = |error: String| AttemptOutcome::Failed {
            status: None,
            error,
        };
        let integration = match self
            .store
            .get_integration(&delivery.organisation, &delivery.integration_id)
            .await
        {
            Ok(i) => i,
            Err(IntegrationError::NotFound(_)) => {
                return failed("the integration no longer exists".into());
            }
            Err(e) => return classify_transport_error(&format!("integration store: {e}")),
        };
        if !integration.enabled && !delivery.is_test {
            return failed("the integration is paused".into());
        }
        let IntegrationConfig::EventSink {
            sink,
            mapping: script,
            credential,
            ..
        } = &integration.config
        else {
            return failed("the integration is not an event sink".into());
        };
        let Some(sink) = self.sinks.get(&delivery.organisation, sink) else {
            return failed(format!(
                "the sink '{sink}' is not offered to this organisation"
            ));
        };

        let payload = match mapping::run(script, &delivery.event_payload).outcome {
            mapping::MappingOutcome::Payload(p) => p,
            mapping::MappingOutcome::Skip => return AttemptOutcome::Skipped,
            mapping::MappingOutcome::Error(e) => return failed(format!("mapping: {e}")),
        };
        let body = match sink.kind {
            SinkKind::OtlpLogs => match otlp::to_logs_request(
                &payload,
                &delivery.organisation,
                Utc::now(),
                delivery.is_test,
            ) {
                Ok(b) => b,
                Err(e) => return failed(format!("mapping: {e}")),
            },
        };

        let mut req = self.http.post(&sink.endpoint).json(&body);
        for (k, v) in &sink.headers {
            req = req.header(k, v);
        }
        if let Some(auth) = &sink.auth {
            let Some(name) = credential.as_deref().filter(|n| !n.is_empty()) else {
                return failed("the integration has no credential, which its sink requires".into());
            };
            let purpose =
                credential_purpose(&delivery.integration_id, &delivery.id, delivery.is_test);
            match self
                .secrets
                .resolve(&delivery.organisation, name, &purpose)
                .await
            {
                Ok(secret) => {
                    let header = zeroize::Zeroizing::new(auth.header_value(secret.expose()));
                    let mut value = match reqwest::header::HeaderValue::from_str(&header) {
                        Ok(v) => v,
                        Err(_) => {
                            return failed(format!(
                                "the secret '{name}' cannot be sent in an HTTP header"
                            ));
                        }
                    };
                    value.set_sensitive(true);
                    req = req.header(auth.header_name(), value);
                }
                Err(e @ (SecretError::NotFound(_) | SecretError::Rejected(..))) => {
                    return failed(e.to_string());
                }
                Err(e @ SecretError::Unavailable(..)) => {
                    return classify_transport_error(&e.to_string());
                }
            }
        }
        match req.send().await {
            Ok(resp) => {
                let retry_after = resp
                    .headers()
                    .get(reqwest::header::RETRY_AFTER)
                    .and_then(|v| v.to_str().ok())
                    .map(String::from);
                classify_response(resp.status().as_u16(), retry_after.as_deref())
            }
            Err(e) => classify_transport_error(&e.without_url().to_string()),
        }
    }
}
