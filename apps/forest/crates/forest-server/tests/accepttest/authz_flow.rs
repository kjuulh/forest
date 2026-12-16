use forest_grpc_interface::*;
use tonic::metadata::MetadataValue;

use crate::accepttest::fixtures::fixture;

fn authed_request<T>(token: &str, inner: T) -> tonic::Request<T> {
    let mut req = tonic::Request::new(inner);
    let val: MetadataValue<_> = format!("Bearer {}", token).parse().expect("valid metadata");
    req.metadata_mut().insert("authorization", val);
    req
}

fn unauthed_request<T>(inner: T) -> tonic::Request<T> {
    tonic::Request::new(inner)
}

async fn register_user(fixture: &crate::accepttest::fixtures::Fixture) -> String {
    let mut users = fixture.users();
    let username = format!("user-{}", uuid::Uuid::now_v7());
    let email = format!("{}@test.com", uuid::Uuid::now_v7());

    let resp = users
        .register(RegisterRequest {
            username,
            email,
            password: "TestPassword123!".into(),
        })
        .await
        .expect("register user");

    resp.into_inner().tokens.expect("tokens").access_token
}

async fn create_org(fixture: &crate::accepttest::fixtures::Fixture, token: &str) -> String {
    let mut org_client = fixture.organisations();
    let name = format!("org-{}", uuid::Uuid::now_v7());

    org_client
        .create_organisation(authed_request(
            token,
            CreateOrganisationRequest { name: name.clone() },
        ))
        .await
        .expect("create org");

    name
}

async fn setup_org_with_destination(
    fixture: &crate::accepttest::fixtures::Fixture,
    token: &str,
) -> (String, String, String) {
    let org = create_org(fixture, token).await;

    let env_name = format!("env-{}", uuid::Uuid::now_v7());
    fixture
        .environments()
        .create_environment(authed_request(
            token,
            CreateEnvironmentRequest {
                organisation: org.clone(),
                name: env_name.clone(),
                description: None,
                sort_order: 0,
            },
        ))
        .await
        .expect("create env");

    let dest_name = format!("dest-{}", uuid::Uuid::now_v7());
    let mut metadata = std::collections::HashMap::new();
    metadata.insert("cluster_name".into(), "test".into());
    metadata.insert("namespace".into(), "test".into());
    metadata.insert(
        "local_path".into(),
        format!("/tmp/authz-test-{}", uuid::Uuid::now_v7()),
    );

    fixture
        .destinations()
        .create_destination(authed_request(
            token,
            CreateDestinationRequest {
                organisation: org.clone(),
                name: dest_name.clone(),
                environment: env_name.clone(),
                metadata,
                r#type: Some(DestinationType {
                    organisation: "forest".into(),
                    name: "flux".into(),
                    version: 1,
                    description: String::new(),
                    fields: vec![],
                }),
                sensitive_keys: vec![],
            },
        ))
        .await
        .expect("create dest");

    (org, env_name, dest_name)
}

#[tokio::test(flavor = "multi_thread")]
async fn unauthenticated_cannot_list_projects() {
    let fixture = fixture().await.unwrap();
    let mut client = fixture.releases();

    let result = client
        .get_projects(unauthed_request(GetProjectsRequest {
            query: Some(get_projects_request::Query::Organisation(OrganisationRef {
                organisation: "anything".into(),
            })),
        }))
        .await;

    assert!(
        result.is_err(),
        "unauthenticated request should be rejected, got: {:?}",
        result,
    );
    let status = result.unwrap_err();
    assert_eq!(status.code(), tonic::Code::Unauthenticated);
}

#[tokio::test(flavor = "multi_thread")]
async fn unauthenticated_cannot_create_destination() {
    let fixture = fixture().await.unwrap();
    let mut client = fixture.destinations();

    let result = client
        .create_destination(unauthed_request(CreateDestinationRequest {
            organisation: "anything".into(),
            name: "rogue-dest".into(),
            environment: "prod".into(),
            metadata: Default::default(),
            r#type: Some(DestinationType {
                organisation: "forest".into(),
                name: "flux".into(),
                version: 1,
                description: String::new(),
                fields: vec![],
            }),
            sensitive_keys: vec![],
        }))
        .await;

    assert!(
        result.is_err(),
        "unauthenticated request should be rejected",
    );
    assert_eq!(result.unwrap_err().code(), tonic::Code::Unauthenticated);
}

#[tokio::test(flavor = "multi_thread")]
async fn project_id_matches_the_registered_project_and_is_private_to_its_org() {
    let fixture = fixture().await.unwrap();
    let mut releases = fixture.releases();
    let member = register_user(&fixture).await;
    let other = register_user(&fixture).await;
    let org = create_org(&fixture, &member).await;
    let lookup = GetProjectRequest {
        organisation: org.clone(),
        project: "service".into(),
    };
    releases
        .create_project(authed_request(
            &member,
            CreateProjectRequest {
                organisation: org.clone(),
                project: lookup.project.clone(),
            },
        ))
        .await
        .unwrap();

    let id: uuid::Uuid =
        sqlx::query_scalar("SELECT id FROM projects WHERE organisation = $1 AND project = $2")
            .bind(&org)
            .bind(&lookup.project)
            .fetch_one(&fixture.db)
            .await
            .unwrap();
    let response = releases
        .get_project(authed_request(&member, lookup.clone()))
        .await
        .unwrap()
        .into_inner();
    assert_eq!(response.project_id, id.to_string());

    let error = releases
        .get_project(authed_request(&other, lookup))
        .await
        .unwrap_err();
    assert_eq!(error.code(), tonic::Code::PermissionDenied);
}

#[tokio::test(flavor = "multi_thread")]
async fn user_cannot_list_projects_in_other_org() {
    let fixture = fixture().await.unwrap();

    let token_a = register_user(&fixture).await;
    let org_a = create_org(&fixture, &token_a).await;

    fixture
        .releases()
        .create_project(authed_request(
            &token_a,
            CreateProjectRequest {
                organisation: org_a.clone(),
                project: "secret-project".into(),
            },
        ))
        .await
        .expect("create project");

    let token_b = register_user(&fixture).await;

    let result = fixture
        .releases()
        .get_projects(authed_request(
            &token_b,
            GetProjectsRequest {
                query: Some(get_projects_request::Query::Organisation(OrganisationRef {
                    organisation: org_a.clone(),
                })),
            },
        ))
        .await;

    match result {
        Ok(resp) => {
            let projects = resp.into_inner().projects;
            assert!(
                projects.is_empty(),
                "SECURITY: user B can see org A's projects: {:?}",
                projects,
            );
        }
        Err(status) => {
            assert_eq!(
                status.code(),
                tonic::Code::PermissionDenied,
                "expected PermissionDenied, got: {}",
                status,
            );
        }
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn user_cannot_create_destination_in_other_org() {
    let fixture = fixture().await.unwrap();

    let token_a = register_user(&fixture).await;
    let org_a = create_org(&fixture, &token_a).await;
    let env_name = format!("env-{}", uuid::Uuid::now_v7());

    fixture
        .environments()
        .create_environment(authed_request(
            &token_a,
            CreateEnvironmentRequest {
                organisation: org_a.clone(),
                name: env_name.clone(),
                description: None,
                sort_order: 0,
            },
        ))
        .await
        .expect("create env");

    let token_b = register_user(&fixture).await;

    let result = fixture
        .destinations()
        .create_destination(authed_request(
            &token_b,
            CreateDestinationRequest {
                organisation: org_a.clone(),
                name: format!("rogue-dest-{}", uuid::Uuid::now_v7()),
                environment: env_name,
                metadata: Default::default(),
                r#type: Some(DestinationType {
                    organisation: "forest".into(),
                    name: "flux".into(),
                    version: 1,
                    description: String::new(),
                    fields: vec![],
                }),
                sensitive_keys: vec![],
            },
        ))
        .await;

    assert!(
        result.is_err(),
        "SECURITY: user B created a destination in org A's environment",
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn user_cannot_create_environment_in_other_org() {
    let fixture = fixture().await.unwrap();

    let token_a = register_user(&fixture).await;
    let org_a = create_org(&fixture, &token_a).await;

    let token_b = register_user(&fixture).await;

    let result = fixture
        .environments()
        .create_environment(authed_request(
            &token_b,
            CreateEnvironmentRequest {
                organisation: org_a.clone(),
                name: format!("rogue-env-{}", uuid::Uuid::now_v7()),
                description: None,
                sort_order: 0,
            },
        ))
        .await;

    assert!(
        result.is_err(),
        "SECURITY: user B created an environment in org A",
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn user_cannot_delete_destination_in_other_org() {
    let fixture = fixture().await.unwrap();

    let token_a = register_user(&fixture).await;
    let (org_a, _env, dest) = setup_org_with_destination(&fixture, &token_a).await;

    let token_b = register_user(&fixture).await;

    let result = fixture
        .destinations()
        .delete_destination(authed_request(
            &token_b,
            DeleteDestinationRequest {
                name: dest,
                organisation: org_a,
            },
        ))
        .await;

    assert!(
        result.is_err(),
        "SECURITY: user B deleted org A's destination",
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn user_cannot_release_to_other_orgs_destination() {
    let fixture = fixture().await.unwrap();

    let token_a = register_user(&fixture).await;
    let (org_a, _env, _dest) = setup_org_with_destination(&fixture, &token_a).await;

    fixture
        .releases()
        .create_project(authed_request(
            &token_a,
            CreateProjectRequest {
                organisation: org_a.clone(),
                project: "proj-a".into(),
            },
        ))
        .await
        .expect("create project");

    let token_b = register_user(&fixture).await;

    let org_b = create_org(&fixture, &token_b).await;

    let result = fixture
        .releases()
        .annotate_release(authed_request(
            &token_b,
            AnnotateReleaseRequest {
                artifact_id: uuid::Uuid::now_v7().to_string(),
                project: Some(Project {
                    organisation: org_a.clone(),
                    project: "proj-a".into(),
                    readme: String::new(),
                    description: String::new(),
                    metadata: Some(Default::default()),
                }),
                metadata: Default::default(),
                source: Some(Source {
                    user: Some("attacker".into()),
                    email: Some("attacker@evil.com".into()),
                    user_id: None,
                    source_type: Some("ci".into()),
                    run_url: None,
                }),
                context: Some(ArtifactContext {
                    title: "malicious release".into(),
                    description: None,
                    web: None,
                    pr: None,
                }),
                r#ref: Some(Ref {
                    commit_sha: "deadbeef".into(),
                    branch: Some("main".into()),
                    commit_message: None,
                    version: None,
                    repo_url: None,
                }),
                annotation_only: false,
            },
        ))
        .await;

    assert!(
        result.is_err(),
        "SECURITY: user B annotated a release in org A's project",
    );
    let _ = org_b;
}

#[tokio::test(flavor = "multi_thread")]
async fn user_cannot_list_triggers_in_other_org() {
    let fixture = fixture().await.unwrap();

    let token_a = register_user(&fixture).await;
    let org_a = create_org(&fixture, &token_a).await;

    fixture
        .releases()
        .create_project(authed_request(
            &token_a,
            CreateProjectRequest {
                organisation: org_a.clone(),
                project: "proj-triggers".into(),
            },
        ))
        .await
        .expect("create project");

    let token_b = register_user(&fixture).await;

    let mut trigger_client =
        forest_grpc_interface::trigger_service_client::TriggerServiceClient::new(
            fixture.channel.clone(),
        );

    let result = trigger_client
        .list_triggers(authed_request(
            &token_b,
            ListTriggersRequest {
                project: Some(Project {
                    organisation: org_a,
                    project: "proj-triggers".into(),
                    readme: String::new(),
                    description: String::new(),
                    metadata: Some(Default::default()),
                }),
            },
        ))
        .await;

    assert!(
        result.is_err(),
        "SECURITY: user B should not be able to list triggers in org A's project",
    );
    assert_eq!(result.unwrap_err().code(), tonic::Code::PermissionDenied);
}

#[tokio::test(flavor = "multi_thread")]
async fn user_cannot_get_destination_states_for_other_org() {
    let fixture = fixture().await.unwrap();

    let token_a = register_user(&fixture).await;
    let (org_a, _env, _dest) = setup_org_with_destination(&fixture, &token_a).await;

    let token_b = register_user(&fixture).await;

    let result = fixture
        .releases()
        .get_destination_states(authed_request(
            &token_b,
            GetDestinationStatesRequest {
                organisation: org_a,
                project: None,
            },
        ))
        .await;

    assert!(
        result.is_err(),
        "SECURITY: user B should not be able to view org A's destination states",
    );
    assert_eq!(result.unwrap_err().code(), tonic::Code::PermissionDenied);
}

#[tokio::test(flavor = "multi_thread")]
async fn user_cannot_list_environments_in_other_org() {
    let fixture = fixture().await.unwrap();

    let token_a = register_user(&fixture).await;
    let (org_a, _env, _dest) = setup_org_with_destination(&fixture, &token_a).await;

    let token_b = register_user(&fixture).await;

    let result = fixture
        .environments()
        .list_environments(authed_request(
            &token_b,
            ListEnvironmentsRequest {
                organisation: org_a,
            },
        ))
        .await;

    assert!(
        result.is_err(),
        "SECURITY: user B should not be able to list org A's environments",
    );
    assert_eq!(result.unwrap_err().code(), tonic::Code::PermissionDenied);
}

#[tokio::test(flavor = "multi_thread")]
async fn user_cannot_list_destinations_in_other_org() {
    let fixture = fixture().await.unwrap();

    let token_a = register_user(&fixture).await;
    let (org_a, _env, _dest) = setup_org_with_destination(&fixture, &token_a).await;

    let token_b = register_user(&fixture).await;

    let result = fixture
        .destinations()
        .get_destinations(authed_request(
            &token_b,
            GetDestinationsRequest {
                organisation: org_a,
            },
        ))
        .await;

    assert!(
        result.is_err(),
        "SECURITY: user B should not be able to list org A's destinations",
    );
    assert_eq!(result.unwrap_err().code(), tonic::Code::PermissionDenied);
}

#[tokio::test(flavor = "multi_thread")]
async fn user_cannot_get_release_intent_states_for_other_org() {
    let fixture = fixture().await.unwrap();

    let token_a = register_user(&fixture).await;
    let org_a = create_org(&fixture, &token_a).await;

    let token_b = register_user(&fixture).await;

    let result = fixture
        .releases()
        .get_release_intent_states(authed_request(
            &token_b,
            GetReleaseIntentStatesRequest {
                organisation: org_a,
                project: None,
                include_completed: false,
                exclude_previews: false,
            },
        ))
        .await;

    assert!(
        result.is_err(),
        "SECURITY: user B should not be able to view org A's release intent states",
    );
    assert_eq!(result.unwrap_err().code(), tonic::Code::PermissionDenied);
}

#[tokio::test(flavor = "multi_thread")]
async fn user_cannot_check_drift_for_other_orgs_project() {
    let fixture = fixture().await.unwrap();

    let token_a = register_user(&fixture).await;
    let org_a = create_org(&fixture, &token_a).await;
    fixture
        .releases()
        .create_project(authed_request(
            &token_a,
            CreateProjectRequest {
                organisation: org_a.clone(),
                project: "drift-a".into(),
            },
        ))
        .await
        .expect("create project");

    let token_b = register_user(&fixture).await;
    let status = fixture
        .releases()
        .check_drift(authed_request(
            &token_b,
            CheckDriftRequest {
                project: Some(Project {
                    organisation: org_a.clone(),
                    project: "drift-a".into(),
                    ..Default::default()
                }),
                environment: "dev".into(),
                destination: String::new(),
            },
        ))
        .await
        .expect_err("user B must not check drift on org A's project");

    assert_eq!(status.code(), tonic::Code::PermissionDenied, "{status:?}");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_member_who_is_not_an_admin_cannot_check_drift() {
    let fixture = fixture().await.unwrap();

    let token_a = register_user(&fixture).await;
    let org_a = create_org(&fixture, &token_a).await;
    fixture
        .releases()
        .create_project(authed_request(
            &token_a,
            CreateProjectRequest {
                organisation: org_a.clone(),
                project: "drift-members".into(),
            },
        ))
        .await
        .expect("create project");

    let member = fixture
        .users()
        .register(RegisterRequest {
            username: format!("member-{}", uuid::Uuid::now_v7()),
            email: format!("{}@test.com", uuid::Uuid::now_v7()),
            password: "TestPassword123!".into(),
        })
        .await
        .unwrap()
        .into_inner();
    let member_token = member.tokens.unwrap().access_token;
    let org_id: uuid::Uuid = sqlx::query_scalar("SELECT id FROM organisations WHERE name = $1")
        .bind(&org_a)
        .fetch_one(&fixture.db)
        .await
        .unwrap();
    fixture
        .organisations()
        .add_member(authed_request(
            &token_a,
            AddMemberRequest {
                organisation_id: org_id.to_string(),
                user_id: member.user.unwrap().user_id,
                role: "member".into(),
            },
        ))
        .await
        .expect("add member");

    let status = fixture
        .releases()
        .check_drift(authed_request(
            &member_token,
            CheckDriftRequest {
                project: Some(Project {
                    organisation: org_a.clone(),
                    project: "drift-members".into(),
                    ..Default::default()
                }),
                environment: "dev".into(),
                destination: String::new(),
            },
        ))
        .await
        .expect_err("a non-admin member must not check drift");

    assert_eq!(status.code(), tonic::Code::PermissionDenied, "{status:?}");
}

#[tokio::test(flavor = "multi_thread")]
async fn check_drift_without_a_deploy_says_there_is_nothing_to_compare() {
    let fixture = fixture().await.unwrap();

    let token_a = register_user(&fixture).await;
    let org_a = create_org(&fixture, &token_a).await;
    fixture
        .releases()
        .create_project(authed_request(
            &token_a,
            CreateProjectRequest {
                organisation: org_a.clone(),
                project: "drift-never-deployed".into(),
            },
        ))
        .await
        .expect("create project");

    let status = fixture
        .releases()
        .check_drift(authed_request(
            &token_a,
            CheckDriftRequest {
                project: Some(Project {
                    organisation: org_a.clone(),
                    project: "drift-never-deployed".into(),
                    ..Default::default()
                }),
                environment: "dev".into(),
                destination: String::new(),
            },
        ))
        .await
        .expect_err("no deploy, nothing to compare");

    assert_eq!(status.code(), tonic::Code::FailedPrecondition, "{status:?}");
    assert!(
        status.message().contains("no successful deploy"),
        "{status:?}"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn user_cannot_read_or_write_event_sinks_in_other_org() {
    use forest_grpc_interface::event_sink_service_client::EventSinkServiceClient;

    let fixture = fixture().await.unwrap();
    let token_a = register_user(&fixture).await;
    let org_a = create_org(&fixture, &token_a).await;
    let token_b = register_user(&fixture).await;
    let _org_b = create_org(&fixture, &token_b).await;
    let mut client = EventSinkServiceClient::new(fixture.channel.clone());
    client
        .create_event_sink(authed_request(
            &token_a,
            CreateEventSinkRequest {
                organisation: org_a.clone(),
                name: "sink".into(),
                definition: Some(EventSinkDefinition {
                    sink: "dash0".into(),
                    mapping: "#{}".into(),
                    enabled: true,
                    ..Default::default()
                }),
            },
        ))
        .await
        .expect("org A's admin creates a sink");

    let list = client
        .list_event_sinks(authed_request(
            &token_b,
            ListEventSinksRequest {
                organisation: org_a.clone(),
                matching: None,
            },
        ))
        .await;
    let get = client
        .get_event_sink(authed_request(
            &token_b,
            GetEventSinkRequest {
                organisation: org_a.clone(),
                lookup: Some(get_event_sink_request::Lookup::Name("sink".into())),
            },
        ))
        .await;
    let update = client
        .update_event_sink(authed_request(
            &token_b,
            UpdateEventSinkRequest {
                organisation: org_a.clone(),
                name: "sink".into(),
                enabled: Some(false),
                ..Default::default()
            },
        ))
        .await;
    let delete = client
        .delete_event_sink(authed_request(
            &token_b,
            DeleteEventSinkRequest {
                organisation: org_a.clone(),
                name: "sink".into(),
            },
        ))
        .await;
    let import = client
        .import_event_sink(authed_request(
            &token_b,
            ImportEventSinkRequest {
                organisation: org_a.clone(),
                name: "other".into(),
                id: uuid::Uuid::new_v4().to_string(),
                definition: None,
                created_by: String::new(),
            },
        ))
        .await;
    let unauthenticated = client
        .list_event_sinks(unauthed_request(ListEventSinksRequest {
            organisation: org_a,
            matching: None,
        }))
        .await;

    for (what, result) in [
        ("list", list.map(|_| ())),
        ("get", get.map(|_| ())),
        ("update", update.map(|_| ())),
        ("delete", delete.map(|_| ())),
        ("import", import.map(|_| ())),
    ] {
        assert_eq!(
            result.unwrap_err().code(),
            tonic::Code::PermissionDenied,
            "SECURITY: user B must not {what} org A's event sinks"
        );
    }
    assert_eq!(
        unauthenticated.unwrap_err().code(),
        tonic::Code::Unauthenticated
    );
}
