use forest_grpc_interface::*;
use tonic::metadata::MetadataValue;

use crate::accepttest::fixtures::{
    Fixture, RESTRICTED_FIXTURE_SERVICE_ACCOUNT_KEY, fixture, restricted_fixture,
};

fn authed<T>(token: &str, inner: T) -> tonic::Request<T> {
    let mut req = tonic::Request::new(inner);
    let val: MetadataValue<_> = format!("Bearer {token}").parse().expect("valid metadata");
    req.metadata_mut().insert("authorization", val);
    req
}

async fn registered_user(fixture: &Fixture) -> String {
    fixture
        .users()
        .register(RegisterRequest {
            username: format!("oct-user-{}", uuid::Uuid::now_v7()),
            email: format!("oct-{}@test.com", uuid::Uuid::now_v7()),
            password: "TestPassword123!".into(),
        })
        .await
        .expect("register")
        .into_inner()
        .tokens
        .expect("tokens")
        .access_token
}

async fn create_org(fixture: &Fixture, token: &str) -> (String, String) {
    let name = format!("oct-org-{}", uuid::Uuid::now_v7());
    fixture
        .organisations()
        .create_organisation(authed(
            token,
            CreateOrganisationRequest { name: name.clone() },
        ))
        .await
        .expect("create org");
    let id: uuid::Uuid = sqlx::query_scalar("SELECT id FROM organisations WHERE name = $1")
        .bind(&name)
        .fetch_one(&fixture.db)
        .await
        .expect("org id");
    (id.to_string(), name)
}

async fn machine_app(fixture: &Fixture, token: &str, org_id: &str) -> (String, String) {
    machine_app_with_scopes(
        fixture,
        token,
        org_id,
        &["components:publish", "directory:read"],
    )
    .await
}

pub(super) async fn machine_app_with_scopes(
    fixture: &Fixture,
    token: &str,
    org_id: &str,
    scopes: &[&str],
) -> (String, String) {
    let resp = fixture
        .oauth_apps()
        .create_o_auth_app(authed(
            token,
            CreateOAuthAppRequest {
                organisation_id: org_id.into(),
                name: "CI publisher".into(),
                description: String::new(),
                homepage_url: String::new(),
                redirect_uris: vec!["https://app.example/callback".into()],
                scopes: scopes.iter().map(|s| s.to_string()).collect(),
                grant_types: vec!["client_credentials".into()],
                public: false,
            },
        ))
        .await
        .expect("create app")
        .into_inner();
    (resp.app.expect("app").client_id, resp.client_secret)
}

pub(super) async fn client_token(client_id: &str, client_secret: &str, scopes: &[&str]) -> String {
    restricted_fixture()
        .await
        .unwrap()
        .oauth_apps()
        .issue_client_credentials_token(authed(
            RESTRICTED_FIXTURE_SERVICE_ACCOUNT_KEY,
            IssueClientCredentialsTokenRequest {
                client_id: client_id.into(),
                client_secret: client_secret.into(),
                scopes: scopes.iter().map(|s| s.to_string()).collect(),
            },
        ))
        .await
        .expect("issue client token")
        .into_inner()
        .access_token
}

async fn begin_upload(fixture: &Fixture, token: &str, org: &str) -> Result<String, tonic::Status> {
    fixture
        .registry()
        .begin_upload(authed(
            token,
            BeginUploadRequest {
                name: format!("comp-{}", &uuid::Uuid::now_v7().simple().to_string()[..12]),
                organisation: org.into(),
                version: "0.1.0".into(),
            },
        ))
        .await
        .map(|r| r.into_inner().upload_context)
}

struct Setup {
    fx: Fixture,
    org_name: String,
    client_id: String,
    client_secret: String,
}

async fn setup() -> Setup {
    let fx = fixture().await.unwrap();
    let owner = registered_user(&fx).await;
    let (org_id, org_name) = create_org(&fx, &owner).await;
    let (client_id, client_secret) = machine_app(&fx, &owner, &org_id).await;
    Setup {
        fx,
        org_name,
        client_id,
        client_secret,
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_publish_token_can_begin_an_upload_in_its_own_organisation() {
    let s = setup().await;
    let token = client_token(&s.client_id, &s.client_secret, &["components:publish"]).await;

    let upload = begin_upload(&s.fx, &token, &s.org_name)
        .await
        .expect("a components:publish token may publish in its own org");
    assert!(!upload.is_empty());
}

#[tokio::test(flavor = "multi_thread")]
async fn a_token_without_the_publish_grant_cannot_publish() {
    let s = setup().await;
    let token = client_token(&s.client_id, &s.client_secret, &["directory:read"]).await;

    let err = begin_upload(&s.fx, &token, &s.org_name)
        .await
        .expect_err("directory:read must not reach the registry");
    assert_eq!(err.code(), tonic::Code::PermissionDenied, "{err:?}");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_publish_token_cannot_publish_into_another_organisation() {
    let s = setup().await;
    let token = client_token(&s.client_id, &s.client_secret, &["components:publish"]).await;

    let other_owner = registered_user(&s.fx).await;
    let (_, other_org) = create_org(&s.fx, &other_owner).await;

    let err = begin_upload(&s.fx, &token, &other_org)
        .await
        .expect_err("publishing into another org must be refused");
    assert_eq!(err.code(), tonic::Code::PermissionDenied, "{err:?}");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_publish_token_cannot_call_methods_outside_publishing() {
    let s = setup().await;
    let token = client_token(&s.client_id, &s.client_secret, &["components:publish"]).await;

    let err =
        s.fx.destinations()
            .get_destinations(authed(
                &token,
                GetDestinationsRequest {
                    organisation: s.org_name.clone(),
                },
            ))
            .await
            .expect_err("a publish token must not read the org's destinations");
    assert_eq!(err.code(), tonic::Code::PermissionDenied, "{err:?}");

    let err =
        s.fx.destinations()
            .create_destination(authed(&token, CreateDestinationRequest::default()))
            .await
            .expect_err("a publish token must not create destinations");
    assert_eq!(err.code(), tonic::Code::PermissionDenied, "{err:?}");
}

#[tokio::test(flavor = "multi_thread")]
async fn an_unknown_token_is_still_unauthenticated() {
    let s = setup().await;
    let err = begin_upload(&s.fx, "not-a-real-token", &s.org_name)
        .await
        .expect_err("garbage must not authenticate");
    assert_eq!(err.code(), tonic::Code::Unauthenticated, "{err:?}");
}

async fn releases_read_setup() -> (Setup, String) {
    let fx = fixture().await.unwrap();
    let owner = registered_user(&fx).await;
    let (org_id, org_name) = create_org(&fx, &owner).await;
    let (client_id, client_secret) =
        machine_app_with_scopes(&fx, &owner, &org_id, &["releases:read"]).await;
    let token = client_token(&client_id, &client_secret, &["releases:read"]).await;
    (
        Setup {
            fx,
            org_name,
            client_id,
            client_secret,
        },
        token,
    )
}

fn assert_scope_denied(err: &tonic::Status) {
    assert_eq!(err.code(), tonic::Code::PermissionDenied, "{err:?}");
    assert!(
        err.message().contains("scopes do not cover"),
        "the auth layer, not the handler, must refuse: {err:?}"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_releases_read_token_can_read_release_state_in_its_own_organisation() {
    let (s, token) = releases_read_setup().await;

    s.fx.releases()
        .get_projects(authed(
            &token,
            GetProjectsRequest {
                query: Some(get_projects_request::Query::Organisation(OrganisationRef {
                    organisation: s.org_name.clone(),
                })),
            },
        ))
        .await
        .expect("releases:read may list its org's projects");

    s.fx.releases()
        .get_destination_states(authed(
            &token,
            GetDestinationStatesRequest {
                organisation: s.org_name.clone(),
                project: None,
            },
        ))
        .await
        .expect("releases:read may read its org's destination states");

    s.fx.destinations()
        .get_destinations(authed(
            &token,
            GetDestinationsRequest {
                organisation: s.org_name.clone(),
            },
        ))
        .await
        .expect("releases:read may list its org's destinations");

    s.fx.environments()
        .list_environments(authed(
            &token,
            ListEnvironmentsRequest {
                organisation: s.org_name.clone(),
            },
        ))
        .await
        .expect("releases:read may list its org's environments");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_releases_read_token_cannot_read_another_organisation() {
    let (s, token) = releases_read_setup().await;
    let other_owner = registered_user(&s.fx).await;
    let (_, other_org) = create_org(&s.fx, &other_owner).await;

    let err =
        s.fx.releases()
            .get_destination_states(authed(
                &token,
                GetDestinationStatesRequest {
                    organisation: other_org.clone(),
                    project: None,
                },
            ))
            .await
            .expect_err("reading another org's destination states must be refused");
    assert_eq!(err.code(), tonic::Code::PermissionDenied, "{err:?}");

    let err =
        s.fx.destinations()
            .get_destinations(authed(
                &token,
                GetDestinationsRequest {
                    organisation: other_org,
                },
            ))
            .await
            .expect_err("reading another org's destinations must be refused");
    assert_eq!(err.code(), tonic::Code::PermissionDenied, "{err:?}");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_releases_read_token_cannot_approve_or_create() {
    let (s, token) = releases_read_setup().await;

    let err =
        s.fx.releases()
            .approve_plan_stage(authed(
                &token,
                ApprovePlanStageRequest {
                    release_intent_id: uuid::Uuid::now_v7().to_string(),
                    stage_id: "plan".into(),
                },
            ))
            .await
            .expect_err("releases:read must not approve a plan");
    assert_scope_denied(&err);

    let err =
        s.fx.destinations()
            .create_destination(authed(
                &token,
                CreateDestinationRequest {
                    organisation: s.org_name.clone(),
                    ..Default::default()
                },
            ))
            .await
            .expect_err("releases:read must not create a destination");
    assert_scope_denied(&err);

    let err = s
        .fx
        .destinations()
        .reveal_destination_metadata(authed(&token, RevealDestinationMetadataRequest::default()))
        .await
        .expect_err("releases:read must not reveal destination secrets");
    assert_scope_denied(&err);
}
