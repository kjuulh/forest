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
    let project = format!("annotated-{}", uuid::Uuid::now_v7().simple());
    annotate_into(fixture, token, artifact_id, organisation, &project, true).await
}

async fn annotate_into(
    fixture: &Fixture,
    token: &str,
    artifact_id: &str,
    organisation: &str,
    project: &str,
    annotation_only: bool,
) -> tonic::Result<()> {
    fixture
        .releases()
        .annotate_release(authed(
            token,
            AnnotateReleaseRequest {
                artifact_id: artifact_id.into(),
                project: Some(Project {
                    organisation: organisation.into(),
                    project: project.into(),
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
                annotation_only,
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
    let owned = an_artifact_in_an_organisation(annotated).await;
    (owned.fixture, owned.token, owned.artifact_id)
}

struct Owned {
    fixture: Fixture,
    token: String,
    artifact_id: String,
    organisation: String,
    destination: String,
}

async fn an_artifact_in_an_organisation(annotated: bool) -> Owned {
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
    let data = given.data();
    Owned {
        fixture: when.fixture().clone(),
        token: data.auth_token.clone(),
        artifact_id: data.artifact_id.clone(),
        organisation: data.organisation.clone(),
        destination: data.destination_name.clone(),
    }
}

async fn release(
    fixture: &Fixture,
    token: &str,
    artifact_id: &str,
    destination: &str,
) -> tonic::Result<Vec<ReleaseIntent>> {
    fixture
        .releases()
        .release(authed(
            token,
            ReleaseRequest {
                artifact_id: artifact_id.into(),
                destinations: vec![destination.into()],
                environments: vec![],
                force: false,
                use_pipeline: false,
                prepare_only: false,
            },
        ))
        .await
        .map(|resp| resp.into_inner().intents)
}

async fn release_intents_of(fixture: &Fixture, artifact_id: &str) -> i64 {
    let artifact_id: uuid::Uuid = artifact_id.parse().expect("artifact id");
    sqlx::query_scalar("SELECT count(*) FROM release_intents WHERE artifact = $1")
        .bind(artifact_id)
        .fetch_one(&fixture.db)
        .await
        .expect("count release intents")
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
    let owned = an_artifact_in_an_organisation(true).await;

    annotate(
        &owned.fixture,
        &owned.token,
        &owned.artifact_id,
        &owned.organisation,
    )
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

#[tokio::test(flavor = "multi_thread")]
async fn the_owning_organisation_releases_its_artifact() {
    let owned = an_artifact_in_an_organisation(true).await;

    let intents = release(
        &owned.fixture,
        &owned.token,
        &owned.artifact_id,
        &owned.destination,
    )
    .await
    .expect("a member may release their organisation's artifact");
    assert!(!intents.is_empty());
}

#[tokio::test(flavor = "multi_thread")]
async fn another_organisation_cannot_release_the_artifact() {
    let owned = an_artifact_in_an_organisation(true).await;
    let other = outsider(&owned.fixture).await;
    let app_token = an_app_token(&owned.fixture, &other).await;

    for token in [&other.token, &app_token] {
        let err = release(
            &owned.fixture,
            token,
            &owned.artifact_id,
            &owned.destination,
        )
        .await
        .expect_err("another org must not release the artifact");
        assert_eq!(err.code(), tonic::Code::PermissionDenied, "{err:?}");
        assert_eq!(err.message(), "artifact belongs to another organisation");
    }
    assert_eq!(
        release_intents_of(&owned.fixture, &owned.artifact_id).await,
        0
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn an_unannotated_artifact_cannot_be_released_by_anyone() {
    let owned = an_artifact_in_an_organisation(false).await;
    let other = outsider(&owned.fixture).await;
    let app_token = an_app_token(&owned.fixture, &other).await;

    for token in [&other.token, &app_token, &owned.token] {
        let err = release(
            &owned.fixture,
            token,
            &owned.artifact_id,
            &owned.destination,
        )
        .await
        .expect_err("an artifact no project owns has nothing to release into");
        assert_eq!(err.code(), tonic::Code::NotFound, "{err:?}");
    }
    assert_eq!(
        release_intents_of(&owned.fixture, &owned.artifact_id).await,
        0
    );
}

struct Legacy {
    slug: String,
    project: String,
}

async fn a_legacy_annotation_in_another_organisation(owned: &Owned, other: &Outsider) -> Legacy {
    let project = format!("legacy-{}", uuid::Uuid::now_v7().simple());
    owned
        .fixture
        .releases()
        .create_project(authed(
            &other.token,
            CreateProjectRequest {
                organisation: other.organisation.clone(),
                project: project.clone(),
            },
        ))
        .await
        .expect("outsider project");
    let artifact_id: uuid::Uuid = owned.artifact_id.parse().expect("artifact id");
    let slug: String = sqlx::query_scalar(
        "INSERT INTO annotations (artifact_id, slug, metadata, source, context, project_id, ref)
         SELECT a.artifact_id, a.slug || '-legacy', a.metadata, a.source, a.context, p.id, a.ref
         FROM annotations a, projects p
         WHERE a.artifact_id = $1 AND p.organisation = $2 AND p.project = $3
         LIMIT 1
         RETURNING slug",
    )
    .bind(artifact_id)
    .bind(&other.organisation)
    .bind(&project)
    .fetch_one(&owned.fixture.db)
    .await
    .expect("an annotation from before annotating was org-checked");
    Legacy { slug, project }
}

#[tokio::test(flavor = "multi_thread")]
async fn releasing_an_artifact_two_organisations_annotated_needs_both() {
    let owned = an_artifact_in_an_organisation(true).await;
    let other = outsider(&owned.fixture).await;
    a_legacy_annotation_in_another_organisation(&owned, &other).await;

    for token in [&other.token, &owned.token] {
        let err = release(
            &owned.fixture,
            token,
            &owned.artifact_id,
            &owned.destination,
        )
        .await
        .expect_err("a member of only one owner must not release");
        assert_eq!(err.code(), tonic::Code::PermissionDenied, "{err:?}");
    }
    assert_eq!(
        release_intents_of(&owned.fixture, &owned.artifact_id).await,
        0
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_failure_cannot_be_reported_through_another_organisations_annotation() {
    let owned = an_artifact_in_an_organisation(true).await;
    let other = outsider(&owned.fixture).await;
    let slug = a_legacy_annotation_in_another_organisation(&owned, &other)
        .await
        .slug;

    let err = owned
        .fixture
        .releases()
        .report_release_failed(authed(
            &other.token,
            ReportReleaseFailedRequest {
                slug,
                destination: Some(owned.destination.clone()),
                environment: None,
                reason: "cross-org".into(),
            },
        ))
        .await
        .expect_err("the failure would land on the owner's release");
    assert_eq!(err.code(), tonic::Code::PermissionDenied, "{err:?}");
    assert_eq!(
        release_intents_of(&owned.fixture, &owned.artifact_id).await,
        0
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn another_organisations_trigger_cannot_release_a_shared_artifact() {
    let owned = an_artifact_in_an_organisation(true).await;
    let other = outsider(&owned.fixture).await;
    let legacy = a_legacy_annotation_in_another_organisation(&owned, &other).await;

    trigger_service_client::TriggerServiceClient::new(owned.fixture.channel.clone())
        .create_trigger(authed(
            &other.token,
            CreateTriggerRequest {
                project: Some(Project {
                    organisation: other.organisation.clone(),
                    project: legacy.project.clone(),
                    readme: String::new(),
                    description: String::new(),
                    metadata: Some(Default::default()),
                }),
                name: "main".into(),
                branch_pattern: Some("^main$".into()),
                target_destinations: vec![owned.destination.clone()],
                ..Default::default()
            },
        ))
        .await
        .expect("outsider trigger");

    annotate_into(
        &owned.fixture,
        &other.token,
        &owned.artifact_id,
        &other.organisation,
        &legacy.project,
        false,
    )
    .await
    .expect("the outsider may annotate an artifact its organisation already owns");

    assert_eq!(
        release_intents_of(&owned.fixture, &owned.artifact_id).await,
        0
    );
}
