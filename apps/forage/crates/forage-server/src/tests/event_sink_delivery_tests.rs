use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use axum::Router;
use axum::extract::State;
use axum::http::{HeaderMap, StatusCode};
use axum::routing::post;
use forage_core::integrations::event_sink::delivery::{
    EventDeliveryStatus, EventDeliveryStore, InMemoryEventDeliveryStore,
};
use forage_core::integrations::event_sink::secrets::InMemorySecretResolver;
use forage_core::integrations::event_sink::{
    DASH0_TEMPLATE, EVENT_SCHEMA_V1, EventFilters, IntegrationEventRecord, SinkRegistry,
    fixture_event,
};
use forage_core::integrations::{
    CreateIntegrationInput, InMemoryIntegrationStore, IntegrationConfig, IntegrationStore,
    IntegrationType,
};
use tokio::net::TcpListener;

use crate::integration_events::{
    EventDeliveryWorker, Ingested, delivery_http_client, ingest_org_event,
};

#[derive(Clone, Default)]
struct Receiver {
    requests: Arc<Mutex<Vec<(HeaderMap, serde_json::Value)>>>,
    status: Arc<Mutex<Option<StatusCode>>>,
}

async fn receive(
    State(r): State<Receiver>,
    headers: HeaderMap,
    body: axum::Json<serde_json::Value>,
) -> StatusCode {
    r.requests.lock().unwrap().push((headers, body.0));
    r.status.lock().unwrap().unwrap_or(StatusCode::OK)
}

async fn start_receiver() -> (String, Receiver) {
    let receiver = Receiver::default();
    let app = Router::new()
        .route("/v1/logs", post(receive))
        .with_state(receiver.clone());
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    (
        format!("http://127.0.0.1:{}/v1/logs", addr.port()),
        receiver,
    )
}

struct Harness {
    store: Arc<InMemoryIntegrationStore>,
    deliveries: Arc<InMemoryEventDeliveryStore>,
    worker: EventDeliveryWorker,
    receiver: Receiver,
    secrets: Arc<InMemorySecretResolver>,
}

async fn harness(secret_exists: bool) -> Harness {
    let (endpoint, receiver) = start_receiver().await;
    let sinks = SinkRegistry::parse(&format!(
        r#"[{{"name": "dash0-dev", "kind": "otlp_logs", "endpoint": "{endpoint}",
             "headers": {{"Dash0-Dataset": "default"}},
             "auth": {{"scheme": "bearer"}},
             "organisations": ["testorg", "otherorg"]}}]"#
    ))
    .unwrap();
    let mut secrets =
        InMemorySecretResolver::new().with_secret("otherorg", "dash0", "auth_other_org_token");
    if secret_exists {
        secrets = secrets.with_secret("testorg", "dash0", "auth_test_token");
    }
    let secrets = Arc::new(secrets);
    let store = Arc::new(InMemoryIntegrationStore::new());
    let deliveries = Arc::new(InMemoryEventDeliveryStore::new());
    let worker = EventDeliveryWorker {
        store: store.clone(),
        deliveries: deliveries.clone(),
        sinks: Arc::new(sinks),
        secrets: secrets.clone(),
        http: delivery_http_client(),
    };
    Harness {
        store,
        deliveries,
        worker,
        receiver,
        secrets,
    }
}

async fn seed(store: &InMemoryIntegrationStore, mapping: &str, environments: &[&str]) -> String {
    seed_with(store, mapping, environments, Some("dash0")).await
}

async fn seed_with(
    store: &InMemoryIntegrationStore,
    mapping: &str,
    environments: &[&str],
    credential: Option<&str>,
) -> String {
    store
        .create_integration(&CreateIntegrationInput {
            organisation: "testorg".into(),
            integration_type: IntegrationType::EventSink,
            name: format!("sink-{}", uuid::Uuid::new_v4()),
            config: IntegrationConfig::EventSink {
                sink: "dash0-dev".into(),
                mapping: mapping.into(),
                filters: EventFilters {
                    environments: environments.iter().map(|s| s.to_string()).collect(),
                    ..Default::default()
                },
                credential: credential.map(String::from),
            },
            created_by: "u".into(),
        })
        .await
        .unwrap()
        .id
}

fn event() -> IntegrationEventRecord {
    fixture_event("testorg")
}

#[tokio::test]
async fn a_deployment_is_delivered_as_otlp_with_the_orgs_secret_as_bearer_token() {
    let h = harness(true).await;
    let id = seed(&h.store, DASH0_TEMPLATE, &["dev"]).await;
    h.deliveries
        .enqueue(&event(), std::slice::from_ref(&id))
        .await
        .unwrap();

    assert_eq!(h.worker.run_once().await.unwrap(), 1);

    let requests = h.receiver.requests.lock().unwrap().clone();
    assert_eq!(requests.len(), 1);
    let (headers, body) = &requests[0];
    assert_eq!(headers["authorization"], "Bearer auth_test_token");
    assert_eq!(headers["dash0-dataset"], "default");
    let record = &body["resourceLogs"][0]["scopeLogs"][0]["logRecords"][0];
    assert_eq!(record["eventName"], "dash0.deployment");
    assert!(!body.to_string().contains("forest.test"));

    let rows = h.deliveries.list_deliveries(&id, 10).await.unwrap();
    assert_eq!(rows[0].status, EventDeliveryStatus::Delivered);
    assert_eq!(rows[0].last_status_code, Some(200));
    assert!(rows[0].last_error.is_none());

    let resolved = h.secrets.resolved();
    assert_eq!(resolved.len(), 1);
    assert_eq!(resolved[0].organisation, "testorg");
    assert_eq!(resolved[0].name, "dash0");
    assert_eq!(
        resolved[0].purpose,
        format!("integration:{id}/delivery:{}", rows[0].id)
    );
}

#[tokio::test]
async fn test_deliveries_are_marked() {
    let h = harness(true).await;
    let id = seed(&h.store, DASH0_TEMPLATE, &[]).await;
    h.deliveries.enqueue_test(&id, &event()).await.unwrap();
    h.worker.run_once().await.unwrap();
    let body = h.receiver.requests.lock().unwrap()[0].1.to_string();
    assert!(body.contains("forest.test"));
    assert!(h.secrets.resolved()[0].purpose.contains("/test-delivery:"));
}

#[tokio::test]
async fn server_errors_retry_and_client_errors_fail() {
    let h = harness(true).await;
    let id = seed(&h.store, DASH0_TEMPLATE, &[]).await;
    h.deliveries
        .enqueue(&event(), std::slice::from_ref(&id))
        .await
        .unwrap();

    *h.receiver.status.lock().unwrap() = Some(StatusCode::SERVICE_UNAVAILABLE);
    h.worker.run_once().await.unwrap();
    let row = &h.deliveries.list_deliveries(&id, 10).await.unwrap()[0];
    assert_eq!(row.status, EventDeliveryStatus::Retrying);
    assert_eq!(row.last_status_code, Some(503));
    assert!(row.next_attempt_at > chrono::Utc::now());

    let mut second = event();
    second.id = "second".into();
    h.deliveries
        .enqueue(&second, std::slice::from_ref(&id))
        .await
        .unwrap();
    *h.receiver.status.lock().unwrap() = Some(StatusCode::UNAUTHORIZED);
    h.worker.run_once().await.unwrap();
    let rows = h.deliveries.list_deliveries(&id, 10).await.unwrap();
    let failed = rows.iter().find(|r| r.event_id == "second").unwrap();
    assert_eq!(failed.status, EventDeliveryStatus::Failed);
    assert_eq!(failed.last_error.as_deref(), Some("sink answered 401"));
}

#[tokio::test]
async fn a_skipping_mapping_sends_nothing() {
    let h = harness(true).await;
    let id = seed(&h.store, "()", &[]).await;
    h.deliveries
        .enqueue(&event(), std::slice::from_ref(&id))
        .await
        .unwrap();
    h.worker.run_once().await.unwrap();
    assert!(h.receiver.requests.lock().unwrap().is_empty());
    assert_eq!(
        h.deliveries.list_deliveries(&id, 10).await.unwrap()[0].status,
        EventDeliveryStatus::Skipped
    );
}

#[tokio::test]
async fn a_missing_secret_fails_without_sending() {
    let h = harness(false).await;
    let id = seed(&h.store, DASH0_TEMPLATE, &[]).await;
    h.deliveries
        .enqueue(&event(), std::slice::from_ref(&id))
        .await
        .unwrap();
    h.worker.run_once().await.unwrap();
    assert!(h.receiver.requests.lock().unwrap().is_empty());
    let row = &h.deliveries.list_deliveries(&id, 10).await.unwrap()[0];
    assert_eq!(row.status, EventDeliveryStatus::Failed);
    assert_eq!(
        row.last_error.as_deref(),
        Some("the secret 'dash0' does not exist in this organisation")
    );
}

#[tokio::test]
async fn a_sink_with_auth_needs_a_credential() {
    let h = harness(true).await;
    let id = seed_with(&h.store, DASH0_TEMPLATE, &[], None).await;
    h.deliveries
        .enqueue(&event(), std::slice::from_ref(&id))
        .await
        .unwrap();
    h.worker.run_once().await.unwrap();
    assert!(h.receiver.requests.lock().unwrap().is_empty());
    let row = &h.deliveries.list_deliveries(&id, 10).await.unwrap()[0];
    assert_eq!(row.status, EventDeliveryStatus::Failed);
    assert!(row.last_error.as_deref().unwrap().contains("no credential"));
}

#[tokio::test]
async fn a_credential_is_only_ever_resolved_in_the_integrations_own_organisation() {
    let h = harness(false).await;
    let id = seed(&h.store, DASH0_TEMPLATE, &[]).await;
    h.deliveries.enqueue(&event(), &[id]).await.unwrap();
    h.worker.run_once().await.unwrap();
    assert!(
        h.receiver.requests.lock().unwrap().is_empty(),
        "otherorg's same-named secret must not be used"
    );
    assert!(
        h.secrets
            .resolved()
            .iter()
            .all(|r| r.organisation == "testorg")
    );
}

#[tokio::test]
async fn one_failing_integration_does_not_stop_another() {
    let h = harness(true).await;
    let broken = seed(&h.store, "throw \"bad mapping\"", &[]).await;
    let good = seed(&h.store, DASH0_TEMPLATE, &[]).await;
    h.deliveries
        .enqueue(&event(), &[broken.clone(), good.clone()])
        .await
        .unwrap();
    assert_eq!(h.worker.run_once().await.unwrap(), 2);
    assert_eq!(
        h.deliveries.list_deliveries(&broken, 10).await.unwrap()[0].status,
        EventDeliveryStatus::Failed
    );
    assert_eq!(
        h.deliveries.list_deliveries(&good, 10).await.unwrap()[0].status,
        EventDeliveryStatus::Delivered
    );
}

#[tokio::test]
async fn paused_integrations_do_not_deliver_real_events() {
    let h = harness(true).await;
    let id = seed(&h.store, DASH0_TEMPLATE, &[]).await;
    h.store
        .set_integration_enabled("testorg", &id, false)
        .await
        .unwrap();
    h.deliveries
        .enqueue(&event(), std::slice::from_ref(&id))
        .await
        .unwrap();
    h.worker.run_once().await.unwrap();
    assert!(h.receiver.requests.lock().unwrap().is_empty());
}

fn metadata(event: &IntegrationEventRecord) -> HashMap<String, String> {
    [
        ("event_id".to_string(), event.id.clone()),
        ("schema".to_string(), EVENT_SCHEMA_V1.to_string()),
        ("payload".to_string(), event.payload.to_string()),
    ]
    .into()
}

#[tokio::test]
async fn ingesting_enqueues_once_per_matching_integration() {
    let store = InMemoryIntegrationStore::new();
    let deliveries = InMemoryEventDeliveryStore::new();
    let dev = seed(&store, DASH0_TEMPLATE, &["dev"]).await;
    let prod = seed(&store, DASH0_TEMPLATE, &["prod"]).await;
    let e = event();

    let first = ingest_org_event(&store, &deliveries, "testorg", &metadata(&e))
        .await
        .unwrap();
    assert_eq!(first, Ingested::Enqueued(1));
    let again = ingest_org_event(&store, &deliveries, "testorg", &metadata(&e))
        .await
        .unwrap();
    assert_eq!(again, Ingested::Enqueued(0));
    assert_eq!(deliveries.list_deliveries(&dev, 10).await.unwrap().len(), 1);
    assert!(
        deliveries
            .list_deliveries(&prod, 10)
            .await
            .unwrap()
            .is_empty()
    );
}

#[tokio::test]
async fn ingesting_ignores_unknown_schemas_and_other_orgs() {
    let store = InMemoryIntegrationStore::new();
    let deliveries = InMemoryEventDeliveryStore::new();
    seed(&store, DASH0_TEMPLATE, &[]).await;
    let e = event();

    let mut unknown = metadata(&e);
    unknown.insert("schema".into(), "forest.integration_event.v9".into());
    assert_eq!(
        ingest_org_event(&store, &deliveries, "testorg", &unknown)
            .await
            .unwrap(),
        Ingested::Ignored
    );

    assert_eq!(
        ingest_org_event(&store, &deliveries, "otherorg", &metadata(&e))
            .await
            .unwrap(),
        Ingested::Ignored
    );
}

struct FailingResolver(forage_core::integrations::event_sink::secrets::SecretError);

#[async_trait::async_trait]
impl forage_core::integrations::event_sink::secrets::SecretResolver for FailingResolver {
    async fn resolve(
        &self,
        _organisation: &str,
        _name: &str,
        _purpose: &str,
    ) -> Result<
        forage_core::integrations::event_sink::secrets::SecretValue,
        forage_core::integrations::event_sink::secrets::SecretError,
    > {
        Err(self.0.clone())
    }
}

async fn status_after_one_pass_with(
    error: forage_core::integrations::event_sink::secrets::SecretError,
) -> (EventDeliveryStatus, usize) {
    let h = harness(true).await;
    let id = seed(&h.store, DASH0_TEMPLATE, &["dev"]).await;
    h.deliveries
        .enqueue(&event(), std::slice::from_ref(&id))
        .await
        .unwrap();
    let worker = EventDeliveryWorker {
        store: h.store.clone(),
        deliveries: h.deliveries.clone(),
        sinks: h.worker.sinks.clone(),
        secrets: Arc::new(FailingResolver(error)),
        http: delivery_http_client(),
    };

    worker.run_once().await.unwrap();

    let status = h.deliveries.list_deliveries(&id, 10).await.unwrap()[0].status;
    (status, h.receiver.requests.lock().unwrap().len())
}

#[tokio::test]
async fn a_secret_forest_refuses_fails_the_delivery_without_sending() {
    use forage_core::integrations::event_sink::secrets::SecretError;

    let (status, sent) = status_after_one_pass_with(SecretError::Rejected(
        "dash0".into(),
        "PermissionDenied".into(),
    ))
    .await;

    assert_eq!((status, sent), (EventDeliveryStatus::Failed, 0));
}

#[tokio::test]
async fn an_unreachable_secret_store_is_retried() {
    use forage_core::integrations::event_sink::secrets::SecretError;

    let (status, sent) = status_after_one_pass_with(SecretError::Unavailable(
        "dash0".into(),
        "Unavailable".into(),
    ))
    .await;

    assert_eq!((status, sent), (EventDeliveryStatus::Retrying, 0));
}

#[tokio::test]
async fn a_delivery_claimed_too_often_without_an_outcome_fails_without_sending() {
    use forage_core::integrations::event_sink::delivery::MAX_CLAIMS;

    let h = harness(true).await;
    let id = seed(&h.store, DASH0_TEMPLATE, &["dev"]).await;
    h.deliveries
        .enqueue(&event(), std::slice::from_ref(&id))
        .await
        .unwrap();
    for _ in 0..MAX_CLAIMS {
        assert_eq!(
            h.deliveries
                .claim_due(10, std::time::Duration::ZERO)
                .await
                .unwrap()
                .len(),
            1
        );
        tokio::time::sleep(std::time::Duration::from_millis(1)).await;
    }

    h.worker.run_once().await.unwrap();

    let row = &h.deliveries.list_deliveries(&id, 10).await.unwrap()[0];
    assert_eq!(row.status, EventDeliveryStatus::Failed);
    assert!(
        row.last_error
            .as_deref()
            .unwrap_or_default()
            .contains("without an outcome")
    );
    assert!(h.receiver.requests.lock().unwrap().is_empty());
}

#[test]
fn resolve_errors_a_retry_cannot_fix_are_final() {
    use crate::forest_secrets::classify_resolve_error;
    use forage_core::integrations::event_sink::secrets::SecretError;
    use tonic::Code;

    assert!(matches!(
        classify_resolve_error("s", Code::NotFound),
        SecretError::NotFound(_)
    ));
    for code in [
        Code::PermissionDenied,
        Code::Unauthenticated,
        Code::FailedPrecondition,
        Code::InvalidArgument,
    ] {
        assert!(
            matches!(classify_resolve_error("s", code), SecretError::Rejected(..)),
            "{code:?}"
        );
    }
    for code in [
        Code::Unavailable,
        Code::DeadlineExceeded,
        Code::Internal,
        Code::Unknown,
    ] {
        assert!(
            matches!(
                classify_resolve_error("s", code),
                SecretError::Unavailable(..)
            ),
            "{code:?}"
        );
    }
}

#[test]
fn only_an_active_unfiltered_integration_event_subscription_is_ours() {
    use crate::integration_events::subscription_is_ours;

    let ours = forage_grpc::EventSubscription {
        name: "forage-integrations".into(),
        status: "active".into(),
        resource_types: vec!["integration_event".into()],
        ..Default::default()
    };
    assert!(subscription_is_ours(&ours));
    for broken in [
        forage_grpc::EventSubscription {
            status: "paused".into(),
            ..ours.clone()
        },
        forage_grpc::EventSubscription {
            resource_types: vec!["release".into()],
            ..ours.clone()
        },
        forage_grpc::EventSubscription {
            projects: vec!["other".into()],
            ..ours.clone()
        },
    ] {
        assert!(!subscription_is_ours(&broken));
    }
}
