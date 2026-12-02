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
