use axum::body::Body;
use axum::http::{Request, StatusCode};
use forage_core::integrations::event_sink::delivery::EventDeliveryStore;
use forage_core::integrations::event_sink::{
    DASH0_TEMPLATE, EventFilters, IntegrationEventRecord, fixture_event,
};
use forage_core::integrations::{
    CreateIntegrationInput, IntegrationConfig, IntegrationStore, IntegrationType,
};
use tower::ServiceExt;

use crate::test_support::*;

fn main_element(html: &str) -> String {
    let start = html.find("<main").unwrap();
    let end = html.find("</main>").unwrap() + "</main>".len();
    html[start..end].to_string()
}

fn masked_main(html: &str) -> String {
    let main = main_element(html);
    let main = regex::Regex::new(r"\?v=[0-9a-z]+")
        .unwrap()
        .replace_all(&main, "?v=HASH");
    let main = regex::Regex::new(r"[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}")
        .unwrap()
        .replace_all(&main, "UUID");
    regex::Regex::new(r"\d{4}-\d{2}-\d{2} \d{2}:\d{2}:\d{2}")
        .unwrap()
        .replace_all(&main, "TIMESTAMP")
        .into_owned()
}

fn assert_clean(html: &str) {
    assert!(!html.contains("<script>"), "no inline scripts");
    assert!(!html.contains("style="), "no inline styles");
    assert!(!html.contains("auth_"), "no credential material");
}

async fn body_text(resp: axum::response::Response) -> String {
    let body = axum::body::to_bytes(resp.into_body(), usize::MAX).await.unwrap();
    String::from_utf8_lossy(&body).into_owned()
}

fn get(uri: &str, cookie: &str) -> Request<Body> {
    Request::builder()
        .uri(uri)
        .header("cookie", cookie)
        .body(Body::empty())
        .unwrap()
}

fn post(uri: &str, cookie: &str, form: &[(&str, &str)]) -> Request<Body> {
    let body = form
        .iter()
        .map(|(k, v)| format!("{k}={}", urlencoding::encode(v)))
        .collect::<Vec<_>>()
        .join("&");
    Request::builder()
        .method("POST")
        .uri(uri)
        .header("cookie", cookie)
        .header("content-type", "application/x-www-form-urlencoded")
        .body(Body::from(body))
        .unwrap()
}

async fn seed(t: &EventSinkTestState, mapping: &str) -> String {
    t.integrations
        .create_integration(&CreateIntegrationInput {
            organisation: "testorg".into(),
            integration_type: IntegrationType::EventSink,
            name: "Dash0 deployments".into(),
            config: IntegrationConfig::EventSink {
                sink: "dash0-dev".into(),
                mapping: mapping.into(),
                filters: EventFilters {
                    environments: vec!["dev".into()],
                    event_types: vec!["deployment.*".into()],
                    ..Default::default()
                },
                credential: Some("dash0".into()),
            },
            created_by: "user-123".into(),
        })
        .await
        .unwrap()
        .id
}

fn real_event() -> IntegrationEventRecord {
    let mut e = fixture_event("testorg");
    e.id = "0193a1b2-0000-7000-8000-00000000abcd".into();
    e.project = "understory-agent".into();
    e.payload["id"] = e.id.clone().into();
    e.payload["project"] = "understory-agent".into();
    e
}

#[tokio::test]
async fn event_sink_card_and_install_page_need_a_sink_for_the_org() {
    let t = test_state_with_event_sinks("[]", vec![]);
    let cookie = create_test_session(&t.sessions).await;
    let app = crate::build_router(t.state.clone());

    let html = body_text(app.clone().oneshot(get("/orgs/testorg/settings/integrations", &cookie)).await.unwrap()).await;
    assert!(!html.contains("install/event-sink"));
    let resp = app.oneshot(get("/orgs/testorg/settings/integrations/install/event-sink", &cookie)).await.unwrap();
    assert_eq!(resp.status(), StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn install_page_offers_only_the_orgs_sinks_with_the_dash0_template() {
    let t = test_state_with_event_sinks(TEST_EVENT_SINKS, vec![]);
    let cookie = create_test_session(&t.sessions).await;
    let app = crate::build_router(t.state.clone());

    let html = body_text(app.clone().oneshot(get("/orgs/testorg/settings/integrations", &cookie)).await.unwrap()).await;
    assert!(html.contains("/orgs/testorg/settings/integrations/install/event-sink"));

    let resp = app.oneshot(get("/orgs/testorg/settings/integrations/install/event-sink", &cookie)).await.unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let html = body_text(resp).await;
    assert!(html.contains("dash0-dev (OTLP logs)"));
    assert!(html.contains("dash0.deployment"));
    assert_clean(&html);
    insta::assert_snapshot!(masked_main(&html));
}

#[tokio::test]
async fn members_cannot_install_event_sinks() {
    let t = test_state_with_event_sinks(TEST_EVENT_SINKS, vec![]);
    let cookie = create_test_session_member(&t.sessions).await;
    let app = crate::build_router(t.state.clone());
    let resp = app.oneshot(get("/orgs/testorg/settings/integrations/install/event-sink", &cookie)).await.unwrap();
    assert_eq!(resp.status(), StatusCode::FORBIDDEN);
}

#[tokio::test]
async fn creating_with_a_broken_mapping_shows_the_error_and_keeps_the_input() {
    let t = test_state_with_event_sinks(TEST_EVENT_SINKS, vec![]);
    let cookie = create_test_session(&t.sessions).await;
    let app = crate::build_router(t.state.clone());
    let resp = app
        .oneshot(post(
            "/orgs/testorg/settings/integrations/event-sink",
            &cookie,
            &[("_csrf", "test-csrf"), ("name", "Dash0"), ("sink", "dash0-dev"), ("mapping", "let x = ;"), ("environments", "dev")],
        ))
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::UNPROCESSABLE_ENTITY);
    let html = body_text(resp).await;
    assert!(html.contains("The mapping does not compile"), "{html}");
    assert!(html.contains("let x = ;"));
    assert!(t.integrations.list_integrations("testorg").await.unwrap().is_empty());
}

#[tokio::test]
async fn creating_with_a_sink_of_another_org_is_rejected() {
    let t = test_state_with_event_sinks(TEST_EVENT_SINKS, vec![]);
    let cookie = create_test_session(&t.sessions).await;
    let app = crate::build_router(t.state.clone());
    let resp = app
        .oneshot(post(
            "/orgs/testorg/settings/integrations/event-sink",
            &cookie,
            &[("_csrf", "test-csrf"), ("name", "Dash0"), ("sink", "someone-elses"), ("mapping", "()")],
        ))
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::UNPROCESSABLE_ENTITY);
}

#[tokio::test]
async fn creating_an_event_sink_stores_mapping_and_filters_without_rules() {
    let t = test_state_with_event_sinks(TEST_EVENT_SINKS, vec![]);
    let cookie = create_test_session(&t.sessions).await;
    let app = crate::build_router(t.state.clone());
    let resp = app
        .oneshot(post(
            "/orgs/testorg/settings/integrations/event-sink",
            &cookie,
            &[
                ("_csrf", "test-csrf"),
                ("name", "Dash0"),
                ("sink", "dash0-dev"),
                ("credential", "dash0"),
                ("mapping", DASH0_TEMPLATE),
                ("projects", "understory-agent"),
                ("environments", "dev"),
                ("event_types", "deployment.*"),
            ],
        ))
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::SEE_OTHER);
    let created = &t.integrations.list_integrations("testorg").await.unwrap()[0];
    assert_eq!(created.integration_type, IntegrationType::EventSink);
    let IntegrationConfig::EventSink { filters, .. } = &created.config else { panic!() };
    assert_eq!(filters.projects, vec!["understory-agent"]);
    assert!(t.integrations.list_rules(&created.id).await.unwrap().is_empty());
}

#[tokio::test]
async fn bad_csrf_is_rejected() {
    let t = test_state_with_event_sinks(TEST_EVENT_SINKS, vec![]);
    let cookie = create_test_session(&t.sessions).await;
    let app = crate::build_router(t.state.clone());
    let resp = app
        .oneshot(post(
            "/orgs/testorg/settings/integrations/event-sink",
            &cookie,
            &[("_csrf", "wrong"), ("name", "Dash0"), ("sink", "dash0-dev"), ("mapping", "()")],
        ))
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::FORBIDDEN);
}

#[tokio::test]
async fn detail_page_shows_configuration_events_and_deliveries() {
    let t = test_state_with_event_sinks(TEST_EVENT_SINKS, vec![real_event()]);
    let id = seed(&t, DASH0_TEMPLATE).await;
    t.deliveries.enqueue_test(&id, &real_event()).await.unwrap();
    let cookie = create_test_session(&t.sessions).await;
    let app = crate::build_router(t.state.clone());

    let resp = app.oneshot(get(&format!("/orgs/testorg/settings/integrations/{id}"), &cookie)).await.unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let html = body_text(resp).await;
    assert!(html.contains("Event sink · dash0-dev"));
    assert!(html.contains("https://ingress.eu-west-1.aws.dash0.com/v1/logs"));
    assert!(html.contains("deployment.succeeded · understory-agent dev"));
    assert!(html.contains("Pending"));
    assert!(html.contains(r#"<option value="dash0" selected"#), "the stored credential is selected");
    assert_clean(&html);
    insta::assert_snapshot!(masked_main(&html));
}

#[tokio::test]
async fn preview_maps_the_selected_event_into_an_otlp_request_without_sending() {
    let t = test_state_with_event_sinks(TEST_EVENT_SINKS, vec![real_event()]);
    let id = seed(&t, "()").await;
    let cookie = create_test_session(&t.sessions).await;
    let app = crate::build_router(t.state.clone());

    let resp = app
        .oneshot(post(
            &format!("/orgs/testorg/settings/integrations/{id}/preview"),
            &cookie,
            &[
                ("_csrf", "test-csrf"),
                ("name", "Dash0 deployments"),
                ("sink", "dash0-dev"),
                ("mapping", &format!("print(\"mapping \" + event.id);\n{DASH0_TEMPLATE}")),
                ("event_id", "0193a1b2-0000-7000-8000-00000000abcd"),
            ],
        ))
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let html = body_text(resp).await;
    assert!(html.contains("resourceLogs"), "{html}");
    assert!(html.contains("dash0.deployment"));
    assert!(html.contains("mapping 0193a1b2-0000-7000-8000-00000000abcd"));
    assert!(t.deliveries.list_deliveries(&id, 50).await.unwrap().is_empty());
}

#[tokio::test]
async fn preview_reports_mapping_errors_and_uses_an_example_without_events() {
    let t = test_state_with_event_sinks(TEST_EVENT_SINKS, vec![]);
    let id = seed(&t, "()").await;
    let cookie = create_test_session(&t.sessions).await;
    let app = crate::build_router(t.state.clone());
    let resp = app
        .oneshot(post(
            &format!("/orgs/testorg/settings/integrations/{id}/preview"),
            &cookie,
            &[("_csrf", "test-csrf"), ("name", "x"), ("sink", "dash0-dev"), ("mapping", "throw \"boom\"")],
        ))
        .await
        .unwrap();
    let html = body_text(resp).await;
    assert!(html.contains("boom"), "{html}");
    assert!(html.contains("No real events yet"));
}

#[tokio::test]
async fn saving_rejects_a_broken_mapping_inline() {
    let t = test_state_with_event_sinks(TEST_EVENT_SINKS, vec![]);
    let id = seed(&t, "()").await;
    let cookie = create_test_session(&t.sessions).await;
    let app = crate::build_router(t.state.clone());
    let resp = app
        .oneshot(post(
            &format!("/orgs/testorg/settings/integrations/{id}/event-sink"),
            &cookie,
            &[("_csrf", "test-csrf"), ("name", "Dash0 deployments"), ("sink", "dash0-dev"), ("mapping", "#{ a: ")],
        ))
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::UNPROCESSABLE_ENTITY);
    let stored = t.integrations.get_integration("testorg", &id).await.unwrap();
    let IntegrationConfig::EventSink { mapping, .. } = stored.config else { panic!() };
    assert_eq!(mapping, "()");
}

#[tokio::test]
async fn saving_updates_mapping_and_filters() {
    let t = test_state_with_event_sinks(TEST_EVENT_SINKS, vec![]);
    let id = seed(&t, "()").await;
    let cookie = create_test_session(&t.sessions).await;
    let app = crate::build_router(t.state.clone());
    let resp = app
        .oneshot(post(
            &format!("/orgs/testorg/settings/integrations/{id}/event-sink"),
            &cookie,
            &[("_csrf", "test-csrf"), ("name", "Renamed"), ("sink", "dash0-dev"), ("credential", "dash0"), ("mapping", DASH0_TEMPLATE), ("environments", "dev, prod")],
        ))
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::SEE_OTHER);
    let stored = t.integrations.get_integration("testorg", &id).await.unwrap();
    assert_eq!(stored.name, "Renamed");
    let IntegrationConfig::EventSink { filters, .. } = stored.config else { panic!() };
    assert_eq!(filters.environments, vec!["dev", "prod"]);
}

#[tokio::test]
async fn send_test_queues_one_test_delivery_of_the_selected_event() {
    let t = test_state_with_event_sinks(TEST_EVENT_SINKS, vec![real_event()]);
    let id = seed(&t, DASH0_TEMPLATE).await;
    let cookie = create_test_session(&t.sessions).await;
    let app = crate::build_router(t.state.clone());
    let resp = app
        .oneshot(post(
            &format!("/orgs/testorg/settings/integrations/{id}/send-test"),
            &cookie,
            &[("_csrf", "test-csrf"), ("event_id", "0193a1b2-0000-7000-8000-00000000abcd")],
        ))
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::SEE_OTHER);
    let rows = t.deliveries.list_deliveries(&id, 50).await.unwrap();
    assert_eq!(rows.len(), 1);
    assert!(rows[0].is_test);
    assert_eq!(rows[0].event_id, "0193a1b2-0000-7000-8000-00000000abcd");
}

#[tokio::test]
async fn only_failed_deliveries_can_be_resent() {
    use forage_core::integrations::event_sink::delivery::EventDeliveryStatus;
    use forage_core::integrations::event_sink::delivery_domain::AttemptResult;
    let t = test_state_with_event_sinks(TEST_EVENT_SINKS, vec![]);
    let id = seed(&t, DASH0_TEMPLATE).await;
    let row = t.deliveries.enqueue_test(&id, &real_event()).await.unwrap();
    let cookie = create_test_session(&t.sessions).await;
    let app = crate::build_router(t.state.clone());
    let uri = format!("/orgs/testorg/settings/integrations/{id}/deliveries/{row}/resend");

    let resp = app.clone().oneshot(post(&uri, &cookie, &[("_csrf", "test-csrf")])).await.unwrap();
    let location = resp.headers().get("location").unwrap().to_str().unwrap().to_string();
    assert!(location.ends_with("error=not-resendable"), "{location}");

    let claim = t
        .deliveries
        .claim_due(10, std::time::Duration::from_secs(60))
        .await
        .unwrap()
        .into_iter()
        .find(|c| c.delivery.id == row)
        .unwrap();
    let failed = AttemptResult::Failed { status_code: Some(400), reason: "sink answered 400".into() };
    assert!(t.deliveries.record_attempt(&claim, failed, chrono::Utc::now()).await.unwrap());
    let resp = app.oneshot(post(&uri, &cookie, &[("_csrf", "test-csrf")])).await.unwrap();
    let location = resp.headers().get("location").unwrap().to_str().unwrap().to_string();
    assert!(!location.contains("error="), "{location}");
    let rows = t.deliveries.list_deliveries(&id, 50).await.unwrap();
    assert_eq!(rows[0].status, EventDeliveryStatus::Pending);
}

#[tokio::test]
async fn event_sink_actions_reject_other_integration_types() {
    let t = test_state_with_event_sinks(TEST_EVENT_SINKS, vec![]);
    let webhook = t
        .integrations
        .create_integration(&CreateIntegrationInput {
            organisation: "testorg".into(),
            integration_type: IntegrationType::Webhook,
            name: "hook".into(),
            config: IntegrationConfig::Webhook {
                url: "https://example.com".into(),
                secret: None,
                headers: Default::default(),
            },
            created_by: "u".into(),
        })
        .await
        .unwrap();
    let cookie = create_test_session(&t.sessions).await;
    let app = crate::build_router(t.state.clone());
    let resp = app
        .oneshot(post(
            &format!("/orgs/testorg/settings/integrations/{}/send-test", webhook.id),
            &cookie,
            &[("_csrf", "test-csrf")],
        ))
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn a_sink_that_sends_a_credential_requires_an_existing_org_secret() {
    let t = test_state_with_event_sinks(TEST_EVENT_SINKS, vec![]);
    let cookie = create_test_session(&t.sessions).await;
    let app = crate::build_router(t.state.clone());
    let form = |credential: &'static str| {
        vec![
            ("_csrf", "test-csrf"),
            ("name", "Dash0"),
            ("sink", "dash0-dev"),
            ("credential", credential),
            ("mapping", DASH0_TEMPLATE),
        ]
    };

    let resp = app
        .clone()
        .oneshot(post("/orgs/testorg/settings/integrations/event-sink", &cookie, &form("")))
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::UNPROCESSABLE_ENTITY);
    assert!(body_text(resp).await.contains("choose one of the organisation&#39;s secrets"));

    let resp = app
        .oneshot(post("/orgs/testorg/settings/integrations/event-sink", &cookie, &form("nope")))
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::UNPROCESSABLE_ENTITY);
    assert!(body_text(resp).await.contains("does not exist in this organisation"));
    assert!(t.integrations.list_integrations("testorg").await.unwrap().is_empty());
}

#[tokio::test]
async fn the_install_form_offers_the_orgs_secrets_by_name_only() {
    let t = test_state_with_event_sinks(TEST_EVENT_SINKS, vec![]);
    let cookie = create_test_session(&t.sessions).await;
    let app = crate::build_router(t.state.clone());
    let html = body_text(
        app.oneshot(get("/orgs/testorg/settings/integrations/install/event-sink", &cookie))
            .await
            .unwrap(),
    )
    .await;
    assert!(html.contains(r#"<option value="dash0""#));
    assert!(html.contains("/orgs/testorg/settings/secrets"));
    assert!(!html.contains("auth_never_rendered"));
}
