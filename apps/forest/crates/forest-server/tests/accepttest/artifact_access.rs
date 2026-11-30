use forest_grpc_interface::*;
use tonic::metadata::MetadataValue;

use crate::accepttest::fixtures::{Fixture, GivenReleaseFlow, testcase};
use crate::accepttest::release_flow::ReleaseFlowData;

fn authed<T>(token: &str, inner: T) -> tonic::Request<T> {
    let mut req = tonic::Request::new(inner);
    let val: MetadataValue<_> = format!("Bearer {token}").parse().expect("valid metadata");
    req.metadata_mut().insert("authorization", val);
    req
}

async fn outsider(fixture: &Fixture) -> String {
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
    fixture
        .organisations()
        .create_organisation(authed(
            &token,
            CreateOrganisationRequest {
                name: format!("outsider-org-{}", uuid::Uuid::now_v7()),
            },
        ))
        .await
        .expect("outsider org");
    token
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
    let (token, artifact_id) = {
        let data = given.data();
        (data.auth_token.clone(), data.artifact_id.clone())
    };
    (when.fixture().clone(), token, artifact_id)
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
    let other = outsider(&fx).await;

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

    let err = read_files(&fx, &token, &artifact_id)
        .await
        .expect_err("an artifact no project owns has no members to read it");
    assert_eq!(err.code(), tonic::Code::NotFound, "{err:?}");
}

#[tokio::test(flavor = "multi_thread")]
async fn an_unknown_artifact_is_not_found() {
    let (fx, token, _) = an_artifact(true).await;

    let err = read_spec(&fx, &token, &uuid::Uuid::now_v7().to_string())
        .await
        .expect_err("an unknown artifact");
    assert_eq!(err.code(), tonic::Code::NotFound, "{err:?}");
}
