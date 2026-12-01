use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use ed25519_dalek::{Signature, Verifier, VerifyingKey};
use forest_grpc_interface::app_service_client::AppServiceClient;
use forest_grpc_interface::*;
use tonic::metadata::MetadataValue;

use crate::accepttest::fixtures::{
    Fixture, RESTRICTED_FIXTURE_SERVICE_ACCOUNT_KEY, fixture, restricted_fixture,
};

const AUDIENCE: &str = "canopy-ops.connect.ops";

fn authed_request<T>(token: &str, inner: T) -> tonic::Request<T> {
    let mut req = tonic::Request::new(inner);
    let val: MetadataValue<_> = format!("Bearer {token}").parse().expect("valid metadata");
    req.metadata_mut().insert("authorization", val);
    req
}

fn issue(audience: &str) -> IssueAssertionRequest {
    IssueAssertionRequest {
        audience: audience.into(),
        ttl_seconds: 0,
    }
}

async fn user_in_org(fixture: &Fixture) -> (String, String, String) {
    let username = format!("assert-{}", uuid::Uuid::now_v7());
    let registered = fixture
        .users()
        .register(RegisterRequest {
            username: username.clone(),
            email: format!("{}@test.com", uuid::Uuid::now_v7()),
            password: "TestPassword123!".into(),
        })
        .await
        .expect("register user")
        .into_inner();
    let token = registered.tokens.expect("tokens").access_token;
    let user_id = registered.user.expect("user").user_id;

    let org = format!("org-{}", uuid::Uuid::now_v7());
    fixture
        .organisations()
        .create_organisation(authed_request(
            &token,
            CreateOrganisationRequest { name: org.clone() },
        ))
        .await
        .expect("create org");

    (token, user_id, org)
}

async fn published_key(fixture: &Fixture) -> VerifyingKey {
    let jwks = fixture
        .users()
        .get_assertion_keys(GetAssertionKeysRequest {})
        .await
        .expect("keys are public")
        .into_inner()
        .jwks_json;
    let jwks: serde_json::Value = serde_json::from_str(&jwks).unwrap();
    let x = jwks["keys"][0]["x"].as_str().expect("one Ed25519 key");
    let bytes: [u8; 32] = URL_SAFE_NO_PAD.decode(x).unwrap().try_into().unwrap();
    VerifyingKey::from_bytes(&bytes).unwrap()
}

fn claims_if_signed_by(token: &str, key: &VerifyingKey) -> Option<serde_json::Value> {
    let (input, signature) = token.rsplit_once('.')?;
    let signature: [u8; 64] = URL_SAFE_NO_PAD.decode(signature).ok()?.try_into().ok()?;
    key.verify(input.as_bytes(), &Signature::from_bytes(&signature))
        .ok()?;
    let claims = input.split('.').nth(1)?;
    serde_json::from_slice(&URL_SAFE_NO_PAD.decode(claims).ok()?).ok()
}

#[tokio::test(flavor = "multi_thread")]
async fn a_user_gets_an_assertion_that_verifies_against_the_published_keys() {
    let fixture = fixture().await.unwrap();
    let (token, user_id, org) = user_in_org(&fixture).await;

    let issued = fixture
        .users()
        .issue_assertion(authed_request(&token, issue(AUDIENCE)))
        .await
        .expect("a signed-in user may mint")
        .into_inner();

    let claims = claims_if_signed_by(&issued.token, &published_key(&fixture).await)
        .expect("signed by the published key");
    assert_eq!(claims["sub"], user_id);
    assert_eq!(claims["aud"], AUDIENCE);
    assert_eq!(claims["iss"], "http://forage.test.invalid");
    assert!(
        claims["orgs"]
            .as_array()
            .unwrap()
            .contains(&serde_json::json!(org))
    );
    let lifetime = claims["exp"].as_i64().unwrap() - claims["iat"].as_i64().unwrap();
    assert_eq!(lifetime, 120);
    assert_eq!(issued.expires_at, claims["exp"].as_i64().unwrap());
}

#[tokio::test(flavor = "multi_thread")]
async fn an_anonymous_caller_gets_no_assertion() {
    let fixture = fixture().await.unwrap();

    let status = fixture
        .users()
        .issue_assertion(tonic::Request::new(issue(AUDIENCE)))
        .await
        .expect_err("no credential, no assertion");

    assert_eq!(status.code(), tonic::Code::Unauthenticated);
}

#[tokio::test(flavor = "multi_thread")]
async fn an_audience_outside_the_allowed_prefixes_is_refused() {
    let fixture = fixture().await.unwrap();
    let (token, _, _) = user_in_org(&fixture).await;

    for audience in ["", "forest", "https://evil.example", "canopy-ops."] {
        let status = fixture
            .users()
            .issue_assertion(authed_request(&token, issue(audience)))
            .await
            .expect_err("refused");
        assert_eq!(status.code(), tonic::Code::InvalidArgument, "{audience:?}");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_long_requested_lifetime_is_clamped() {
    let fixture = fixture().await.unwrap();
    let (token, _, _) = user_in_org(&fixture).await;

    let issued = fixture
        .users()
        .issue_assertion(authed_request(
            &token,
            IssueAssertionRequest {
                audience: AUDIENCE.into(),
                ttl_seconds: 86_400,
            },
        ))
        .await
        .unwrap()
        .into_inner();

    let claims = claims_if_signed_by(&issued.token, &published_key(&fixture).await).unwrap();
    let lifetime = claims["exp"].as_i64().unwrap() - claims["iat"].as_i64().unwrap();
    assert_eq!(lifetime, 300);
}

async fn personal_access_token(fixture: &Fixture, session: &str, user_id: &str) -> String {
    fixture
        .users()
        .create_personal_access_token(authed_request(
            session,
            CreatePersonalAccessTokenRequest {
                user_id: user_id.into(),
                name: format!("pat-{}", uuid::Uuid::now_v7()),
                scopes: vec![],
                expires_in_seconds: 0,
            },
        ))
        .await
        .expect("create pat")
        .into_inner()
        .raw_token
}

async fn app_token(fixture: &Fixture, session: &str, org: &str) -> String {
    let org_id: uuid::Uuid = sqlx::query_scalar("SELECT id FROM organisations WHERE name = $1")
        .bind(org)
        .fetch_one(&fixture.db)
        .await
        .expect("org id");
    let mut apps = AppServiceClient::new(fixture.channel.clone());
    let app = apps
        .create_app(authed_request(
            session,
            CreateAppRequest {
                organisation_id: org_id.to_string(),
                name: format!("assert-app-{}", uuid::Uuid::now_v7().simple()),
                description: String::new(),
                permissions: vec![],
            },
        ))
        .await
        .expect("create app")
        .into_inner()
        .app
        .expect("app");
    apps.create_app_token(authed_request(
        session,
        CreateAppTokenRequest {
            app_id: app.app_id,
            name: "assert".into(),
            expires_in_seconds: 0,
        },
    ))
    .await
    .expect("app token")
    .into_inner()
    .raw_token
}

async fn refused(fixture: &Fixture, token: &str) -> tonic::Code {
    fixture
        .users()
        .issue_assertion(authed_request(token, issue(AUDIENCE)))
        .await
        .expect_err("only a signed-in session may mint")
        .code()
}

#[tokio::test(flavor = "multi_thread")]
async fn a_personal_access_token_cannot_mint() {
    let fixture = fixture().await.unwrap();
    let (session, user_id, _) = user_in_org(&fixture).await;
    let pat = personal_access_token(&fixture, &session, &user_id).await;

    assert_eq!(refused(&fixture, &pat).await, tonic::Code::PermissionDenied);
}

#[tokio::test(flavor = "multi_thread")]
async fn an_app_token_cannot_mint() {
    let fixture = fixture().await.unwrap();
    let (session, _, org) = user_in_org(&fixture).await;
    let token = app_token(&fixture, &session, &org).await;

    assert_eq!(refused(&fixture, &token).await, tonic::Code::PermissionDenied);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_service_account_cannot_mint() {
    let fixture = restricted_fixture().await.unwrap();

    assert_eq!(
        refused(&fixture, RESTRICTED_FIXTURE_SERVICE_ACCOUNT_KEY).await,
        tonic::Code::PermissionDenied
    );
}
