use forest_grpc_interface::*;
use tonic::metadata::MetadataValue;

use forest_grpc_interface::app_service_client::AppServiceClient;

use crate::accepttest::fixtures::{Fixture, GivenReleaseFlow, testcase};
use crate::accepttest::release_flow::ReleaseFlowData;

fn authed<T>(token: &str, inner: T) -> tonic::Request<T> {
    let mut req = tonic::Request::new(inner);
    let val: MetadataValue<_> = format!("Bearer {token}").parse().expect("valid metadata");
    req.metadata_mut().insert("authorization", val);
    req
}

struct Outsider {
    token: String,
    organisation: String,
}

async fn outsider(fixture: &Fixture) -> Outsider {
    let token = fixture
        .users()
        .register(RegisterRequest {
            username: format!("outsider-{}", uuid::Uuid::now_v7()),
            email: format!("outsider-{}@test.com", uuid::Uuid::now_v7()),
            password: "TestPassword123!".into(),
        })
        .await
        .expect("register outsider")
        .into_inner()
        .tokens
        .expect("tokens")
        .access_token;
    let organisation = format!("outsider-org-{}", uuid::Uuid::now_v7());
    fixture
        .organisations()
        .create_organisation(authed(
            &token,
            CreateOrganisationRequest {
                name: organisation.clone(),
            },
        ))
        .await
        .expect("outsider org");
    Outsider {
        token,
        organisation,
    }
}

async fn an_app_token(fixture: &Fixture, owner: &Outsider) -> String {
    let org_id: uuid::Uuid = sqlx::query_scalar("SELECT id FROM organisations WHERE name = $1")
        .bind(&owner.organisation)
        .fetch_one(&fixture.db)
        .await
        .expect("outsider org id");
    let mut apps = AppServiceClient::new(fixture.channel.clone());
    let app = apps
        .create_app(authed(
            &owner.token,
            CreateAppRequest {
                organisation_id: org_id.to_string(),
                name: format!("outsider-app-{}", uuid::Uuid::now_v7().simple()),
                description: String::new(),
                permissions: vec![],
            },
        ))
        .await
        .expect("create app")
        .into_inner()
        .app
        .expect("app");
    apps.create_app_token(authed(
        &owner.token,
        CreateAppTokenRequest {
            app_id: app.app_id,
            name: "outsider".into(),
            expires_in_seconds: 0,
        },
    ))
    .await
    .expect("app token")
    .into_inner()
    .raw_token
}

async fn annotate(
    fixture: &Fixture,
    token: &str,
    artifact_id: &str,
    organisation: &str,
) -> tonic::Result<()> {
    fixture
        .releases()
        .annotate_release(authed(
            token,
            AnnotateReleaseRequest {
                artifact_id: artifact_id.into(),
                project: Some(Project {
                    organisation: organisation.into(),
                    project: format!("annotated-{}", uuid::Uuid::now_v7().simple()),
                    readme: String::new(),
                    description: String::new(),
                    metadata: Some(Default::default()),
                }),
                metadata: Default::default(),
                source: Some(Source {
                    user: None,
                    email: None,
                    user_id: None,
                    source_type: Some("ci".into()),
                    run_url: None,
                }),
                context: Some(ArtifactContext {
                    title: "annotate".into(),
                    description: None,
                    web: None,
                    pr: None,
                }),
                r#ref: Some(Ref {
                    commit_sha: "abc123def456".into(),
                    branch: Some("main".into()),
                    commit_message: None,
                    version: None,
                    repo_url: None,
                }),
                annotation_only: true,
            },
        ))
        .await
        .map(|_| ())
}

async fn read_spec(fixture: &Fixture, token: &str, artifact_id: &str) -> tonic::Result<String> {
    fixture
        .artifacts()
        .get_artifact_spec(authed(
            token,
            GetArtifactSpecRequest {
                artifact_id: artifact_id.into(),
            },
        ))
        .await
        .map(|r| r.into_inner().content)
}

async fn read_files(
    fixture: &Fixture,
    token: &str,
    artifact_id: &str,
) -> tonic::Result<Vec<ArtifactFile>> {
    fixture
        .artifacts()
        .get_artifact_files(authed(
            token,
            GetArtifactFilesRequest {
                artifact_id: artifact_id.into(),
                category: None,
            },
        ))
        .await
        .map(|r| r.into_inner().files)
}

async fn an_artifact(annotated: bool) -> (Fixture, String, String) {
    let (fixture, token, artifact_id, _) = an_artifact_in_an_organisation(annotated).await;
    (fixture, token, artifact_id)
}

async fn an_artifact_in_an_organisation(annotated: bool) -> (Fixture, String, String, String) {
    let (given, when, _then) = testcase::<ReleaseFlowData>().await.unwrap();
    let suffix = uuid::Uuid::now_v7();
    let env = format!("accept-env-{suffix}");
    let given = given
        .a_registered_user()
        .await
        .an_organisation(&format!("test-org-{suffix}"))
        .await
        .an_environment(&env)
        .await
        .a_destination(&format!("accept-dest-{suffix}"), &env)
        .await
        .an_uploaded_artifact()
        .await;
    let given = if annotated {
        given.an_annotated_release().await
    } else {
        given
    };
    let (token, artifact_id, organisation) = {
        let data = given.data();
        (
            data.auth_token.clone(),
            data.artifact_id.clone(),
            data.organisation.clone(),
        )
    };
    (when.fixture().clone(), token, artifact_id, organisation)
}

#[tokio::test(flavor = "multi_thread")]
async fn a_member_reads_their_organisations_artifact() {
    let (fx, token, artifact_id) = an_artifact(true).await;

    read_spec(&fx, &token, &artifact_id)
        .await
        .expect("a member may read the spec");
    let files = read_files(&fx, &token, &artifact_id)
        .await
        .expect("a member may read the files");
    assert!(!files.is_empty());
}

#[tokio::test(flavor = "multi_thread")]
async fn another_organisation_cannot_read_the_artifact() {
    let (fx, _, artifact_id) = an_artifact(true).await;
    let other = outsider(&fx).await.token;

    let err = read_spec(&fx, &other, &artifact_id)
        .await
        .expect_err("another org must not read the spec");
    assert_eq!(err.code(), tonic::Code::PermissionDenied, "{err:?}");

    let err = read_files(&fx, &other, &artifact_id)
        .await
        .expect_err("another org must not read the files");
    assert_eq!(err.code(), tonic::Code::PermissionDenied, "{err:?}");
}

#[tokio::test(flavor = "multi_thread")]
async fn an_unannotated_artifact_is_not_found_for_users() {
    let (fx, token, artifact_id) = an_artifact(false).await;

    let err = read_spec(&fx, &token, &artifact_id)
        .await
        .expect_err("an artifact no project owns has no members to read it");
    assert_eq!(err.code(), tonic::Code::NotFound, "{err:?}");

    let err = read_files(&fx, &token, &artifact_id)
        .await
        .expect_err("an artifact no project owns has no members to read it");
    assert_eq!(err.code(), tonic::Code::NotFound, "{err:?}");
}

#[tokio::test(flavor = "multi_thread")]
async fn another_organisations_app_cannot_read_the_artifact() {
    let (fx, _, artifact_id) = an_artifact(true).await;
    let other = outsider(&fx).await;
    let app_token = an_app_token(&fx, &other).await;

    let err = read_spec(&fx, &app_token, &artifact_id)
        .await
        .expect_err("another org's app must not read the spec");
    assert_eq!(err.code(), tonic::Code::PermissionDenied, "{err:?}");

    let err = read_files(&fx, &app_token, &artifact_id)
        .await
        .expect_err("another org's app must not read the files");
    assert_eq!(err.code(), tonic::Code::PermissionDenied, "{err:?}");
}

#[tokio::test(flavor = "multi_thread")]
async fn another_organisation_cannot_annotate_the_artifact_to_read_it() {
    let (fx, _, artifact_id) = an_artifact(true).await;
    let other = outsider(&fx).await;

    let err = annotate(&fx, &other.token, &artifact_id, &other.organisation)
        .await
        .expect_err("another org must not claim the artifact");
    assert_eq!(err.code(), tonic::Code::PermissionDenied, "{err:?}");

    let err = read_spec(&fx, &other.token, &artifact_id)
        .await
        .expect_err("the refused annotation grants no read");
    assert_eq!(err.code(), tonic::Code::PermissionDenied, "{err:?}");
}

#[tokio::test(flavor = "multi_thread")]
async fn another_organisations_app_cannot_annotate_the_artifact() {
    let (fx, _, artifact_id) = an_artifact(true).await;
    let other = outsider(&fx).await;
    let app_token = an_app_token(&fx, &other).await;

    let err = annotate(&fx, &app_token, &artifact_id, &other.organisation)
        .await
        .expect_err("another org's app must not claim the artifact");
    assert_eq!(err.code(), tonic::Code::PermissionDenied, "{err:?}");
}

#[tokio::test(flavor = "multi_thread")]
async fn the_owning_organisation_may_annotate_its_artifact_again() {
    let (fx, token, artifact_id, organisation) = an_artifact_in_an_organisation(true).await;

    annotate(&fx, &token, &artifact_id, &organisation)
        .await
        .expect("the owning org may annotate again");
}

#[tokio::test(flavor = "multi_thread")]
async fn an_unknown_artifact_is_not_found() {
    let (fx, token, _) = an_artifact(true).await;

    let err = read_spec(&fx, &token, &uuid::Uuid::now_v7().to_string())
        .await
        .expect_err("an unknown artifact");
    assert_eq!(err.code(), tonic::Code::NotFound, "{err:?}");
}
