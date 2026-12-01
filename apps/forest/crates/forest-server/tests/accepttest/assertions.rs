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

const ASSERTIONS: &str = "assertions:issue";
const A_DAY: i64 = 86_400;

async fn org_id(fixture: &Fixture, org: &str) -> uuid::Uuid {
    sqlx::query_scalar("SELECT id FROM organisations WHERE name = $1")
        .bind(org)
        .fetch_one(&fixture.db)
        .await
        .expect("org id")
}

async fn create_app(
    fixture: &Fixture,
    token: &str,
    org: &str,
    permissions: &[&str],
) -> tonic::Result<String> {
    let org_id = org_id(fixture, org).await;
    AppServiceClient::new(fixture.channel.clone())
        .create_app(authed_request(
            token,
            CreateAppRequest {
                organisation_id: org_id.to_string(),
                name: format!("assert-app-{}", uuid::Uuid::now_v7().simple()),
                description: String::new(),
                permissions: permissions.iter().map(|p| p.to_string()).collect(),
            },
        ))
        .await
        .map(|r| r.into_inner().app.expect("app").app_id)
}

async fn create_app_token(
    fixture: &Fixture,
    token: &str,
    app_id: &str,
    expires_in_seconds: i64,
) -> tonic::Result<String> {
    AppServiceClient::new(fixture.channel.clone())
        .create_app_token(authed_request(
            token,
            CreateAppTokenRequest {
                app_id: app_id.into(),
                name: "assert".into(),
                expires_in_seconds,
            },
        ))
        .await
        .map(|r| r.into_inner().raw_token)
}

async fn org_member(fixture: &Fixture, admin_session: &str, org: &str) -> String {
    let member = fixture
        .users()
        .register(RegisterRequest {
            username: format!("member-{}", uuid::Uuid::now_v7()),
            email: format!("{}@test.com", uuid::Uuid::now_v7()),
            password: "TestPassword123!".into(),
        })
        .await
        .expect("register member")
        .into_inner();
    fixture
        .organisations()
        .add_member(authed_request(
            admin_session,
            AddMemberRequest {
                organisation_id: org_id(fixture, org).await.to_string(),
                user_id: member.user.expect("user").user_id,
                role: "member".into(),
            },
        ))
        .await
        .expect("add member");
    member.tokens.expect("tokens").access_token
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
async fn an_app_an_admin_granted_assertions_mints_one_naming_the_app() {
    let fixture = fixture().await.unwrap();
    let (session, _, org) = user_in_org(&fixture).await;
    let app_id = create_app(&fixture, &session, &org, &[ASSERTIONS])
        .await
        .expect("an admin session may grant assertions");
    let token = create_app_token(&fixture, &session, &app_id, A_DAY)
        .await
        .unwrap();

    let issued = fixture
        .users()
        .issue_assertion(authed_request(&token, issue(AUDIENCE)))
        .await
        .expect("a granted app may mint")
        .into_inner();

    let claims = claims_if_signed_by(&issued.token, &published_key(&fixture).await).unwrap();
    assert_eq!(claims["sub"], app_id);
    assert_eq!(claims["actor_type"], "app");
    assert_eq!(claims["orgs"], serde_json::json!([org]));
    assert!(
        claims["preferred_username"]
            .as_str()
            .unwrap()
            .starts_with("app:")
    );
    assert!(claims.get("email").is_none());
}

#[tokio::test(flavor = "multi_thread")]
async fn an_app_without_the_grant_cannot_mint() {
    let fixture = fixture().await.unwrap();
    let (session, _, org) = user_in_org(&fixture).await;
    let app_id = create_app(&fixture, &session, &org, &[]).await.unwrap();
    let token = create_app_token(&fixture, &session, &app_id, 0)
        .await
        .unwrap();

    assert_eq!(
        refused(&fixture, &token).await,
        tonic::Code::PermissionDenied
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_personal_access_token_cannot_grant_assertions_to_an_app() {
    let fixture = fixture().await.unwrap();
    let (session, user_id, org) = user_in_org(&fixture).await;
    let pat = personal_access_token(&fixture, &session, &user_id).await;

    let status = create_app(&fixture, &pat, &org, &[ASSERTIONS])
        .await
        .expect_err("granting needs a session");

    assert_eq!(status.code(), tonic::Code::PermissionDenied);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_member_who_is_not_an_admin_cannot_grant_assertions_or_mint_tokens_for_it() {
    let fixture = fixture().await.unwrap();
    let (admin, _, org) = user_in_org(&fixture).await;
    let member = org_member(&fixture, &admin, &org).await;

    let status = create_app(&fixture, &member, &org, &[ASSERTIONS])
        .await
        .expect_err("granting needs an admin");
    assert_eq!(status.code(), tonic::Code::PermissionDenied);

    let app_id = create_app(&fixture, &admin, &org, &[ASSERTIONS])
        .await
        .unwrap();
    let status = create_app_token(&fixture, &member, &app_id, A_DAY)
        .await
        .expect_err("its tokens need an admin");
    assert_eq!(status.code(), tonic::Code::PermissionDenied);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_token_for_a_granted_app_must_expire_within_ninety_days() {
    let fixture = fixture().await.unwrap();
    let (session, _, org) = user_in_org(&fixture).await;
    let app_id = create_app(&fixture, &session, &org, &[ASSERTIONS])
        .await
        .unwrap();

    for expires_in_seconds in [0, 91 * A_DAY] {
        let status = create_app_token(&fixture, &session, &app_id, expires_in_seconds)
            .await
            .expect_err("unbounded or too long");
        assert_eq!(
            status.code(),
            tonic::Code::InvalidArgument,
            "{expires_in_seconds}"
        );
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_service_account_cannot_mint() {
    let fixture = restricted_fixture().await.unwrap();

    assert_eq!(
        refused(&fixture, RESTRICTED_FIXTURE_SERVICE_ACCOUNT_KEY).await,
        tonic::Code::PermissionDenied
    );
}

async fn granted_app_token(fixture: &Fixture) -> (String, String, String, String) {
    let (session, user_id, org) = user_in_org(&fixture).await;
    let app_id = create_app(fixture, &session, &org, &[ASSERTIONS])
        .await
        .unwrap();
    let token = create_app_token(fixture, &session, &app_id, A_DAY)
        .await
        .unwrap();
    (token, app_id, user_id, org)
}

#[tokio::test(flavor = "multi_thread")]
async fn a_granted_app_token_without_a_bounded_expiry_cannot_mint() {
    let fixture = fixture().await.unwrap();
    let (token, app_id, _, _) = granted_app_token(&fixture).await;
    sqlx::query("UPDATE app_tokens SET expires_at = NULL WHERE app_id = $1::uuid")
        .bind(&app_id)
        .execute(&fixture.db)
        .await
        .unwrap();

    assert_eq!(
        refused(&fixture, &token).await,
        tonic::Code::PermissionDenied
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_granted_app_stops_minting_when_its_creator_is_no_longer_an_admin() {
    let fixture = fixture().await.unwrap();
    let (token, _, user_id, org) = granted_app_token(&fixture).await;
    sqlx::query(
        "UPDATE organisation_members SET role = 'member'
         WHERE user_id = $1::uuid
           AND organisation_id = (SELECT id FROM organisations WHERE name = $2)",
    )
    .bind(&user_id)
    .bind(&org)
    .execute(&fixture.db)
    .await
    .unwrap();

    assert_eq!(
        refused(&fixture, &token).await,
        tonic::Code::PermissionDenied
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_suspended_app_cannot_mint() {
    let fixture = fixture().await.unwrap();
    let (token, app_id, _, _) = granted_app_token(&fixture).await;
    sqlx::query("UPDATE apps SET suspended = true WHERE id = $1::uuid")
        .bind(&app_id)
        .execute(&fixture.db)
        .await
        .unwrap();

    assert_ne!(
        fixture
            .users()
            .issue_assertion(authed_request(&token, issue(AUDIENCE)))
            .await
            .map(|_| ())
            .unwrap_err()
            .code(),
        tonic::Code::Ok
    );
}
