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
use forage_core::integrations::event_sink::definitions::{
    EventSinkInput, ForestEventSinks, InMemoryEventSinks,
};
use forage_core::integrations::{
    CreateIntegrationInput, InMemoryIntegrationStore, IntegrationConfig, IntegrationStore,
    IntegrationType,
};
use tokio::net::TcpListener;

use crate::integration_events::{
    EventDeliveryWorker, Ingested, delivery_http_client, ingest_org_event,
    move_event_sinks_to_forest,
};

const TOKEN: &str = "service-token";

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
    store: Arc<InMemoryEventSinks>,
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
    let store = Arc::new(InMemoryEventSinks::new());
    let deliveries = Arc::new(InMemoryEventDeliveryStore::new());
    let worker = EventDeliveryWorker {
        sinks: store.clone(),
        service_token: TOKEN.into(),
        deliveries: deliveries.clone(),
        kinds: Arc::new(sinks),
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

async fn seed(store: &InMemoryEventSinks, mapping: &str, environments: &[&str]) -> String {
    seed_with(store, mapping, environments, Some("dash0")).await
}

fn input(mapping: &str, environments: &[&str], credential: Option<&str>) -> EventSinkInput {
    EventSinkInput {
        sink: "dash0-dev".into(),
        credential: credential.map(String::from),
        filters: EventFilters {
            environments: environments.iter().map(|s| s.to_string()).collect(),
            ..Default::default()
        },
        mapping: mapping.into(),
        enabled: true,
    }
}

async fn seed_with(
    store: &InMemoryEventSinks,
    mapping: &str,
    environments: &[&str],
    credential: Option<&str>,
) -> String {
    store
        .create_event_sink(
            TOKEN,
            "testorg",
            &format!("sink-{}", uuid::Uuid::new_v4()),
            input(mapping, environments, credential),
        )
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
    let sink = h.store.all().into_iter().find(|s| s.id == id).unwrap();
    h.store
        .update_event_sink(
            TOKEN,
            "testorg",
            &sink.name,
            EventSinkInput {
                enabled: false,
                ..sink.input()
            },
            None,
        )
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
    let store = InMemoryEventSinks::new();
    let deliveries = InMemoryEventDeliveryStore::new();
    let dev = seed(&store, DASH0_TEMPLATE, &["dev"]).await;
    let prod = seed(&store, DASH0_TEMPLATE, &["prod"]).await;
    let e = event();

    let first = ingest_org_event(&store, TOKEN, &deliveries, "testorg", &metadata(&e))
        .await
        .unwrap();
    assert_eq!(first, Ingested::Enqueued(1));
    let again = ingest_org_event(&store, TOKEN, &deliveries, "testorg", &metadata(&e))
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
    let store = InMemoryEventSinks::new();
    let deliveries = InMemoryEventDeliveryStore::new();
    seed(&store, DASH0_TEMPLATE, &[]).await;
    let e = event();

    let mut unknown = metadata(&e);
    unknown.insert("schema".into(), "forest.integration_event.v9".into());
    assert_eq!(
        ingest_org_event(&store, TOKEN, &deliveries, "testorg", &unknown)
            .await
            .unwrap(),
        Ingested::Ignored
    );

    assert_eq!(
        ingest_org_event(&store, TOKEN, &deliveries, "otherorg", &metadata(&e))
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
        sinks: h.store.clone(),
        service_token: TOKEN.into(),
        deliveries: h.deliveries.clone(),
        kinds: h.worker.kinds.clone(),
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
    use crate::integration_events::INTEGRATION_SUBSCRIPTION;
    let subscription_is_ours =
        |s: &forage_grpc::EventSubscription| INTEGRATION_SUBSCRIPTION.is_ours(s);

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

fn stored_sink(name: &str) -> CreateIntegrationInput {
    CreateIntegrationInput {
        organisation: "testorg".into(),
        integration_type: IntegrationType::EventSink,
        name: name.into(),
        config: IntegrationConfig::EventSink {
            sink: "dash0-dev".into(),
            mapping: DASH0_TEMPLATE.into(),
            filters: EventFilters {
                event_types: vec!["deployment.*".into()],
                ..Default::default()
            },
            credential: Some("dash0".into()),
        },
        created_by: "kasper".into(),
    }
}

#[tokio::test]
async fn stored_event_sinks_move_to_forest_once_with_their_ids() {
    let store = InMemoryIntegrationStore::new();
    let sinks = InMemoryEventSinks::new();
    let stored = store.create_integration(&stored_sink("dash0")).await.unwrap();

    let first = move_event_sinks_to_forest(&store, &sinks, TOKEN).await.unwrap();
    let again = move_event_sinks_to_forest(&store, &sinks, TOKEN).await.unwrap();

    assert_eq!((first, again), (1, 0));
    assert_eq!(sinks.imported_ids(), vec![stored.id.clone()]);
    let moved = &sinks.all()[0];
    assert_eq!(moved.id, stored.id);
    assert_eq!(moved.name, "dash0");
    assert_eq!(moved.credential.as_deref(), Some("dash0"));
    assert_eq!(moved.filters.event_types, vec!["deployment.*"]);
    assert!(store.list_unmoved_event_sinks().await.unwrap().is_empty());
}

#[tokio::test]
async fn a_moved_sink_keeps_delivering_and_its_history_stays_attached() {
    let h = harness(true).await;
    let store = InMemoryIntegrationStore::new();
    let stored = store.create_integration(&stored_sink("dash0")).await.unwrap();
    h.deliveries
        .enqueue(&event(), std::slice::from_ref(&stored.id))
        .await
        .unwrap();

    move_event_sinks_to_forest(&store, h.store.as_ref(), TOKEN)
        .await
        .unwrap();
    h.worker.run_once().await.unwrap();

    let rows = h.deliveries.list_deliveries(&stored.id, 10).await.unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].status, EventDeliveryStatus::Delivered);
    assert_eq!(h.receiver.requests.lock().unwrap().len(), 1);
}

type Sink = forage_core::integrations::event_sink::definitions::EventSink;
type PlatformResult<T> = Result<T, forage_core::platform::PlatformError>;

fn down<T>() -> PlatformResult<T> {
    Err(forage_core::platform::PlatformError::Unavailable("down".into()))
}

struct UnavailableForest;

#[async_trait::async_trait]
impl ForestEventSinks for UnavailableForest {
    async fn list_event_sinks(&self, _: &str, _: &str) -> PlatformResult<Vec<Sink>> {
        down()
    }
    async fn list_all_event_sinks(&self, _: &str) -> PlatformResult<Vec<Sink>> {
        down()
    }
    async fn matching_event_sinks(
        &self,
        _: &str,
        _: &IntegrationEventRecord,
    ) -> PlatformResult<Vec<Sink>> {
        down()
    }
    async fn get_event_sink(&self, _: &str, _: &str, _: &str) -> PlatformResult<Option<Sink>> {
        down()
    }
    async fn create_event_sink(
        &self,
        _: &str,
        _: &str,
        _: &str,
        _: EventSinkInput,
    ) -> PlatformResult<Sink> {
        down()
    }
    async fn update_event_sink(
        &self,
        _: &str,
        _: &str,
        _: &str,
        _: EventSinkInput,
        _: Option<i64>,
    ) -> PlatformResult<Sink> {
        down()
    }
    async fn delete_event_sink(&self, _: &str, _: &str, _: &str) -> PlatformResult<()> {
        down()
    }
    async fn import_event_sink(&self, _: &str, _: &Sink) -> PlatformResult<bool> {
        down()
    }
}

#[tokio::test]
async fn an_unavailable_forest_leaves_stored_sinks_to_move_on_the_next_pass() {
    let store = InMemoryIntegrationStore::new();
    store.create_integration(&stored_sink("dash0")).await.unwrap();

    assert!(
        move_event_sinks_to_forest(&store, &UnavailableForest, TOKEN)
            .await
            .is_err()
    );
    assert_eq!(store.list_unmoved_event_sinks().await.unwrap().len(), 1);
}

#[tokio::test]
async fn an_unavailable_forest_retries_the_delivery_and_never_acknowledges_an_event() {
    let h = harness(true).await;
    let id = seed(&h.store, DASH0_TEMPLATE, &[]).await;
    h.deliveries
        .enqueue(&event(), std::slice::from_ref(&id))
        .await
        .unwrap();
    let worker = EventDeliveryWorker {
        sinks: Arc::new(UnavailableForest),
        service_token: TOKEN.into(),
        deliveries: h.deliveries.clone(),
        kinds: h.worker.kinds.clone(),
        secrets: h.secrets.clone(),
        http: delivery_http_client(),
    };

    worker.run_once().await.unwrap();
    let ingest = ingest_org_event(
        &UnavailableForest,
        TOKEN,
        h.deliveries.as_ref(),
        "testorg",
        &metadata(&fixture_event("testorg")),
    )
    .await;

    assert_eq!(
        h.deliveries.list_deliveries(&id, 10).await.unwrap()[0].status,
        EventDeliveryStatus::Retrying
    );
    assert!(ingest.is_err());
}
