use std::sync::Arc;

use axum::body::Body;
use axum::http::{Request, StatusCode};
use tower::ServiceExt;

use crate::test_support::*;

const VALUE: &str = "auth_very_secret_value_123";

fn main_element(html: &str) -> String {
    let start = html.find("<main").unwrap();
    let end = html.find("</main>").unwrap() + "</main>".len();
    html[start..end].to_string()
}

async fn body_text(resp: axum::response::Response) -> String {
    let body = axum::body::to_bytes(resp.into_body(), usize::MAX).await.unwrap();
    String::from_utf8_lossy(&body).into_owned()
}

fn get(uri: &str, cookie: &str) -> Request<Body> {
    Request::builder().uri(uri).header("cookie", cookie).body(Body::empty()).unwrap()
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

struct Setup {
    app: axum::Router,
    sessions: Arc<forage_core::session::InMemorySessionStore>,
    secrets: Arc<MockSecretsClient>,
}

fn setup(secrets: MockSecretsClient) -> Setup {
    let secrets = Arc::new(secrets);
    let (state, sessions) = test_state_with(MockForestClient::new(), MockPlatformClient::new());
    let state = state.with_secrets_client(secrets.clone());
    Setup { app: crate::build_router(state), sessions, secrets }
}

#[tokio::test]
async fn the_secrets_page_lists_names_and_metadata_never_values() {
    let s = setup(MockSecretsClient::with_secret("testorg", "dash0", VALUE));
    let cookie = create_test_session(&s.sessions).await;
    let resp = s.app.oneshot(get("/orgs/testorg/settings/secrets", &cookie)).await.unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let html = body_text(resp).await;
    assert!(html.contains("dash0"));
    assert!(html.contains("Version 1"));
    assert!(html.contains(r#"href="/orgs/testorg/settings/secrets""#), "listed in org settings navigation");
    assert!(!html.contains(VALUE));
    assert!(!html.contains("<script>"));
    assert!(!html.contains("style="));
    insta::assert_snapshot!(main_element(&html));
}

#[tokio::test]
async fn value_inputs_are_write_only() {
    let s = setup(MockSecretsClient::with_secret("testorg", "dash0", VALUE));
    let cookie = create_test_session(&s.sessions).await;
    let html = body_text(s.app.oneshot(get("/orgs/testorg/settings/secrets", &cookie)).await.unwrap()).await;
    for input in regex::Regex::new(r#"<input[^>]*name="value"[^>]*>"#).unwrap().find_iter(&html) {
        let input = input.as_str();
        assert!(input.contains(r#"type="password""#), "{input}");
        assert!(input.contains(r#"autocomplete="off""#), "{input}");
        assert!(!input.contains("value="), "never prefilled: {input}");
    }
}

#[tokio::test]
async fn an_admin_adds_a_secret_and_the_value_never_comes_back() {
    let s = setup(MockSecretsClient::default());
    let cookie = create_test_session(&s.sessions).await;
    let resp = s
        .app
        .clone()
        .oneshot(post(
            "/orgs/testorg/settings/secrets",
            &cookie,
            &[("_csrf", "test-csrf"), ("name", "dash0"), ("value", VALUE)],
        ))
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::SEE_OTHER);
    let location = resp.headers()["location"].to_str().unwrap().to_string();
    assert_eq!(location, "/orgs/testorg/settings/secrets?saved=dash0");
    assert!(!location.contains(VALUE));

    let stored = s.secrets.secrets.lock().unwrap().clone();
    assert_eq!(stored.len(), 1);
    assert_eq!(stored[0].organisation, "testorg");
    assert_eq!(stored[0].value, VALUE);

    let html = body_text(s.app.oneshot(get(&location, &cookie)).await.unwrap()).await;
    assert!(html.contains("Secret dash0 saved."));
    assert!(!html.contains(VALUE));
}

#[tokio::test]
async fn replacing_a_secret_bumps_its_version() {
    let s = setup(MockSecretsClient::with_secret("testorg", "dash0", "old"));
    let cookie = create_test_session(&s.sessions).await;
    s.app
        .oneshot(post(
            "/orgs/testorg/settings/secrets",
            &cookie,
            &[("_csrf", "test-csrf"), ("name", "dash0"), ("value", VALUE)],
        ))
        .await
        .unwrap();
    let stored = s.secrets.secrets.lock().unwrap().clone();
    assert_eq!(stored.len(), 1);
    assert_eq!(stored[0].version, 2);
}

#[tokio::test]
async fn invalid_input_is_rejected_without_echoing_the_value() {
    let s = setup(MockSecretsClient::default());
    let cookie = create_test_session(&s.sessions).await;
    for (name, value, expected) in [
        ("bad name", VALUE, "1-128 characters"),
        ("dash0", "", "needs a value"),
    ] {
        let resp = s
            .app
            .clone()
            .oneshot(post(
                "/orgs/testorg/settings/secrets",
                &cookie,
                &[("_csrf", "test-csrf"), ("name", name), ("value", value)],
            ))
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::UNPROCESSABLE_ENTITY);
        let html = body_text(resp).await;
        assert!(html.contains(expected), "{expected}");
        assert!(!html.contains(VALUE));
    }
    let oversized = "x".repeat(64 * 1024 + 1);
    let resp = s
        .app
        .oneshot(post(
            "/orgs/testorg/settings/secrets",
            &cookie,
            &[("_csrf", "test-csrf"), ("name", "big"), ("value", &oversized)],
        ))
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::UNPROCESSABLE_ENTITY);
    assert!(s.secrets.secrets.lock().unwrap().is_empty());
}

#[tokio::test]
async fn writes_check_csrf() {
    let s = setup(MockSecretsClient::default());
    let cookie = create_test_session(&s.sessions).await;
    let resp = s
        .app
        .oneshot(post(
            "/orgs/testorg/settings/secrets",
            &cookie,
            &[("_csrf", "wrong"), ("name", "dash0"), ("value", VALUE)],
        ))
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::FORBIDDEN);
    assert!(s.secrets.secrets.lock().unwrap().is_empty());
}

#[tokio::test]
async fn members_see_the_list_but_cannot_write() {
    let s = setup(MockSecretsClient::with_secret("testorg", "dash0", VALUE));
    let cookie = create_test_session_member(&s.sessions).await;
    let html = body_text(s.app.clone().oneshot(get("/orgs/testorg/settings/secrets", &cookie)).await.unwrap()).await;
    assert!(html.contains("dash0"));
    assert!(!html.contains(r#"name="value""#));
    assert!(html.contains("Only an organisation admin"));

    let resp = s
        .app
        .clone()
        .oneshot(post(
            "/orgs/testorg/settings/secrets",
            &cookie,
            &[("_csrf", "test-csrf"), ("name", "dash0"), ("value", "x")],
        ))
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::FORBIDDEN);
    let resp = s
        .app
        .oneshot(post("/orgs/testorg/settings/secrets/dash0/delete", &cookie, &[("_csrf", "test-csrf")]))
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::FORBIDDEN);
    assert_eq!(s.secrets.secrets.lock().unwrap()[0].value, VALUE);
}

#[tokio::test]
async fn forest_refusing_a_write_is_shown_as_an_error() {
    let s = setup(MockSecretsClient { refuse_writes: true, ..Default::default() });
    let cookie = create_test_session(&s.sessions).await;
    let resp = s
        .app
        .oneshot(post(
            "/orgs/testorg/settings/secrets",
            &cookie,
            &[("_csrf", "test-csrf"), ("name", "dash0"), ("value", VALUE)],
        ))
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::FORBIDDEN);
    let html = body_text(resp).await;
    assert!(html.contains("only an organisation admin"));
    assert!(!html.contains(VALUE));
}

#[tokio::test]
async fn an_admin_deletes_a_secret() {
    let s = setup(MockSecretsClient::with_secret("testorg", "dash0", VALUE));
    let cookie = create_test_session(&s.sessions).await;
    let resp = s
        .app
        .oneshot(post("/orgs/testorg/settings/secrets/dash0/delete", &cookie, &[("_csrf", "test-csrf")]))
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::SEE_OTHER);
    assert_eq!(resp.headers()["location"], "/orgs/testorg/settings/secrets?deleted=dash0");
    assert!(s.secrets.secrets.lock().unwrap().is_empty());
}

#[tokio::test]
async fn non_members_cannot_see_another_orgs_secrets() {
    let s = setup(MockSecretsClient::with_secret("otherorg", "dash0", VALUE));
    let cookie = create_test_session(&s.sessions).await;
    let resp = s.app.oneshot(get("/orgs/otherorg/settings/secrets", &cookie)).await.unwrap();
    assert_ne!(resp.status(), StatusCode::OK);
}

fn configured_secret() -> StoredSecret {
    let mut s = StoredSecret::new("testorg", "dash0", VALUE);
    s.version = 2;
    s.description = "Dash0 ingest token".into();
    s.rotate_after_days = Some(1);
    s.use_policy = vec!["integration:abc".into(), "destination:prod-*".into()];
    s.used_by = vec![forage_core::platform::SecretUsage {
        kind: "destination".into(),
        name: "prod-eu".into(),
        key: "dash0_token".into(),
    }];
    s
}

async fn setup_with_integration(secrets: MockSecretsClient) -> Setup {
    use forage_core::integrations::{
        CreateIntegrationInput, IntegrationConfig, IntegrationStore, IntegrationType,
    };
    let secrets = Arc::new(secrets);
    let (state, sessions, integrations) =
        test_state_with_integrations(MockForestClient::new(), MockPlatformClient::new());
    integrations
        .create_integration(&CreateIntegrationInput {
            organisation: "testorg".into(),
            integration_type: IntegrationType::EventSink,
            name: "Dash0 deployments".into(),
            config: IntegrationConfig::EventSink {
                sink: "dash0-dev".into(),
                mapping: String::new(),
                filters: Default::default(),
                credential: Some("dash0".into()),
            },
            created_by: "user-123".into(),
        })
        .await
        .unwrap();
    let state = state.with_secrets_client(secrets.clone());
    Setup { app: crate::build_router(state), sessions, secrets }
}

#[tokio::test]
async fn the_list_shows_settings_rotation_and_who_uses_each_secret() {
    let s = setup_with_integration(MockSecretsClient::with(configured_secret())).await;
    let cookie = create_test_session(&s.sessions).await;
    let html = body_text(s.app.oneshot(get("/orgs/testorg/settings/secrets", &cookie)).await.unwrap()).await;

    assert!(html.contains("Dash0 ingest token"));
    assert!(html.contains("Rotation due"));
    assert!(html.contains("integration:abc, destination:prod-*"));
    assert!(html.contains("destination prod-eu"), "destinations Forest reports");
    assert!(html.contains("integration Dash0 deployments"), "integrations Forage knows");
    assert!(html.contains(r#"href="/orgs/testorg/settings/secrets/dash0""#));
    assert!(!html.contains(VALUE));
}

#[tokio::test]
async fn the_secret_page_shows_versions_and_settings_never_the_value() {
    let mut secret = configured_secret();
    secret.disabled = vec![2];
    let s = setup_with_integration(MockSecretsClient::with(secret)).await;
    let cookie = create_test_session(&s.sessions).await;
    let resp = s.app.oneshot(get("/orgs/testorg/settings/secrets/dash0", &cookie)).await.unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let html = body_text(resp).await;

    assert!(html.contains("v2") && html.contains("v1"));
    assert!(html.contains("Latest version disabled"));
    assert!(html.contains("never falls back to an older version"));
    assert!(html.contains(r#"action="/orgs/testorg/settings/secrets/dash0/versions/1/disable""#));
    assert!(!html.contains(r#"action="/orgs/testorg/settings/secrets/dash0/versions/2/disable""#), "already disabled");
    assert!(html.contains("integration:abc\ndestination:prod-*"), "the policy is editable one per line");
    assert!(!html.contains(VALUE));
    assert!(!html.contains("<script>"));
    insta::assert_snapshot!(main_element(&html));
}

#[tokio::test]
async fn an_unknown_secret_page_is_not_found() {
    let s = setup(MockSecretsClient::default());
    let cookie = create_test_session(&s.sessions).await;
    let resp = s.app.oneshot(get("/orgs/testorg/settings/secrets/nope", &cookie)).await.unwrap();
    assert_eq!(resp.status(), StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn an_admin_saves_description_rotation_and_policy() {
    let s = setup(MockSecretsClient::with_secret("testorg", "dash0", VALUE));
    let cookie = create_test_session(&s.sessions).await;
    let resp = s
        .app
        .oneshot(post(
            "/orgs/testorg/settings/secrets/dash0/settings",
            &cookie,
            &[
                ("_csrf", "test-csrf"),
                ("description", "  for Dash0  "),
                ("rotate_after_days", "90"),
                ("policy", "destination:prod-*\n\n  project:api  \n"),
            ],
        ))
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::SEE_OTHER);
    assert_eq!(resp.headers()["location"], "/orgs/testorg/settings/secrets/dash0?updated=1");

    let stored = s.secrets.secrets.lock().unwrap()[0].clone();
    assert_eq!(stored.description, "for Dash0");
    assert_eq!(stored.rotate_after_days, Some(90));
    assert_eq!(stored.use_policy, ["destination:prod-*", "project:api"]);
    assert_eq!(stored.value, VALUE, "settings never touch the value");
}

#[tokio::test]
async fn an_empty_policy_and_interval_clear_them() {
    let s = setup(MockSecretsClient::with(configured_secret()));
    let cookie = create_test_session(&s.sessions).await;
    s.app
        .oneshot(post(
            "/orgs/testorg/settings/secrets/dash0/settings",
            &cookie,
            &[
                ("_csrf", "test-csrf"),
                ("description", ""),
                ("rotate_after_days", ""),
                ("policy", ""),
                ("policy_seen", "integration:abc\ndestination:prod-*"),
            ],
        ))
        .await
        .unwrap();
    let stored = s.secrets.secrets.lock().unwrap()[0].clone();
    assert_eq!(stored.rotate_after_days, None);
    assert!(stored.use_policy.is_empty());
}

#[tokio::test]
async fn a_policy_forest_refuses_is_shown_on_the_page() {
    let s = setup(MockSecretsClient::with_secret("testorg", "dash0", VALUE));
    let cookie = create_test_session(&s.sessions).await;
    let resp = s
        .app
        .oneshot(post(
            "/orgs/testorg/settings/secrets/dash0/settings",
            &cookie,
            &[("_csrf", "test-csrf"), ("policy", "nonsense")],
        ))
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::BAD_REQUEST);
    let html = body_text(resp).await;
    assert!(html.contains("not a valid use-policy selector"));
}

#[tokio::test]
async fn a_bad_interval_is_rejected_before_forest_is_called() {
    let s = setup(MockSecretsClient::with_secret("testorg", "dash0", VALUE));
    let cookie = create_test_session(&s.sessions).await;
    let resp = s
        .app
        .oneshot(post(
            "/orgs/testorg/settings/secrets/dash0/settings",
            &cookie,
            &[("_csrf", "test-csrf"), ("rotate_after_days", "soon")],
        ))
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(s.secrets.secrets.lock().unwrap()[0].rotate_after_days, None);
}

#[tokio::test]
async fn an_admin_disables_a_version() {
    let mut secret = StoredSecret::new("testorg", "dash0", VALUE);
    secret.version = 2;
    let s = setup(MockSecretsClient::with(secret));
    let cookie = create_test_session(&s.sessions).await;
    let resp = s
        .app
        .oneshot(post(
            "/orgs/testorg/settings/secrets/dash0/versions/2/disable",
            &cookie,
            &[("_csrf", "test-csrf")],
        ))
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::SEE_OTHER);
    assert_eq!(resp.headers()["location"], "/orgs/testorg/settings/secrets/dash0?disabled=2");
    assert_eq!(s.secrets.secrets.lock().unwrap()[0].disabled, [2]);
}

#[tokio::test]
async fn members_cannot_change_settings_or_disable_versions() {
    let s = setup(MockSecretsClient::with_secret("testorg", "dash0", VALUE));
    let cookie = create_test_session_member(&s.sessions).await;
    for (uri, form) in [
        ("/orgs/testorg/settings/secrets/dash0/settings", vec![("_csrf", "test-csrf"), ("policy", "")]),
        ("/orgs/testorg/settings/secrets/dash0/versions/1/disable", vec![("_csrf", "test-csrf")]),
    ] {
        let resp = s.app.clone().oneshot(post(uri, &cookie, &form)).await.unwrap();
        assert_eq!(resp.status(), StatusCode::FORBIDDEN, "{uri}");
    }
    let stored = s.secrets.secrets.lock().unwrap()[0].clone();
    assert!(stored.disabled.is_empty());

    let html = body_text(s.app.oneshot(get("/orgs/testorg/settings/secrets/dash0", &cookie)).await.unwrap()).await;
    assert!(!html.contains("/disable\""), "no disable buttons for members");
    assert!(html.contains("Only an organisation admin can change settings"));
}

#[tokio::test]
async fn settings_and_disable_check_csrf() {
    let s = setup(MockSecretsClient::with_secret("testorg", "dash0", VALUE));
    let cookie = create_test_session(&s.sessions).await;
    for uri in [
        "/orgs/testorg/settings/secrets/dash0/settings",
        "/orgs/testorg/settings/secrets/dash0/versions/1/disable",
    ] {
        let resp = s.app.clone().oneshot(post(uri, &cookie, &[("_csrf", "wrong")])).await.unwrap();
        assert_eq!(resp.status(), StatusCode::FORBIDDEN, "{uri}");
    }
}

#[tokio::test]
async fn an_unchanged_policy_is_not_sent_so_a_stale_page_cannot_widen_it() {
    let mut secret = StoredSecret::new("testorg", "dash0", VALUE);
    secret.use_policy = vec!["destination:prod".into()];
    let s = setup(MockSecretsClient::with(secret));
    let cookie = create_test_session(&s.sessions).await;

    let resp = s
        .app
        .oneshot(post(
            "/orgs/testorg/settings/secrets/dash0/settings",
            &cookie,
            &[("_csrf", "test-csrf"), ("description", "d"), ("policy", ""), ("policy_seen", "")],
        ))
        .await
        .unwrap();

    assert_eq!(resp.status(), StatusCode::SEE_OTHER);
    let stored = s.secrets.secrets.lock().unwrap()[0].clone();
    assert_eq!(stored.use_policy, ["destination:prod"]);
    assert_eq!(stored.description, "d");
}

#[tokio::test]
async fn a_policy_change_from_a_stale_page_is_refused() {
    let mut secret = StoredSecret::new("testorg", "dash0", VALUE);
    secret.use_policy = vec!["destination:prod".into()];
    let s = setup(MockSecretsClient::with(secret));
    let cookie = create_test_session(&s.sessions).await;

    let resp = s
        .app
        .oneshot(post(
            "/orgs/testorg/settings/secrets/dash0/settings",
            &cookie,
            &[("_csrf", "test-csrf"), ("policy", "project:any"), ("policy_seen", "")],
        ))
        .await
        .unwrap();

    assert_eq!(resp.status(), StatusCode::BAD_REQUEST);
    assert!(body_text(resp).await.contains("changed since this page was opened"));
    assert_eq!(s.secrets.secrets.lock().unwrap()[0].use_policy, ["destination:prod"]);
}
