use forest_grpc_interface::*;
use tonic::metadata::MetadataValue;

use forest_grpc_interface::policy_service_client::PolicyServiceClient;
use forest_grpc_interface::release_health_service_client::ReleaseHealthServiceClient;
use forest_grpc_interface::signal_service_client::SignalServiceClient;

use crate::accepttest::fixtures::{Fixture, GivenReleaseFlow, WhenReleaseFlow, testcase};
use crate::accepttest::release_flow::ReleaseFlowData;

fn authed<T>(token: &str, inner: T) -> tonic::Request<T> {
    let mut req = tonic::Request::new(inner);
    let val: MetadataValue<_> = format!("Bearer {token}").parse().expect("valid metadata");
    req.metadata_mut().insert("authorization", val);
    req
}

struct Intent {
    fixture: Fixture,
    token: String,
    organisation: String,
    project: String,
    release_intent_id: String,
    destination: String,
    environment: String,
}

async fn a_released_intent() -> Intent {
    let (given, when, _then) = testcase::<ReleaseFlowData>().await.unwrap();
    let suffix = uuid::Uuid::now_v7();
    let env = format!("accept-env-{suffix}");
    given
        .a_registered_user()
        .await
        .an_organisation(&format!("test-org-{suffix}"))
        .await
        .an_environment(&env)
        .await
        .a_destination(&format!("accept-dest-{suffix}"), &env)
        .await
        .an_uploaded_artifact()
        .await
        .an_annotated_release()
        .await;
    let when = when.release_is_triggered().await.expect("release");
    let data = when.data();
    let project: String = sqlx::query_scalar(
        "SELECT p.project FROM release_intents ri JOIN projects p ON p.id = ri.project_id
         WHERE ri.id = $1",
    )
    .bind(
        data.release_intent_id
            .parse::<uuid::Uuid>()
            .expect("intent id"),
    )
    .fetch_one(&when.fixture().db)
    .await
    .expect("intent project");
    Intent {
        fixture: when.fixture().clone(),
        token: data.auth_token.clone(),
        organisation: data.organisation.clone(),
        project,
        release_intent_id: data.release_intent_id.clone(),
        destination: data.destination_name.clone(),
        environment: data.destination_environment.clone(),
    }
}

struct Outsider {
    token: String,
    project: Project,
}

async fn an_outsider_with_an_approval_policy(fixture: &Fixture, environment: &str) -> Outsider {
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
    let project = format!("outsider-project-{}", uuid::Uuid::now_v7().simple());
    fixture
        .releases()
        .create_project(authed(
            &token,
            CreateProjectRequest {
                organisation: organisation.clone(),
                project: project.clone(),
            },
        ))
        .await
        .expect("outsider project");
    let project = Project {
        organisation,
        project,
        readme: String::new(),
        description: String::new(),
        metadata: Some(Default::default()),
    };
    PolicyServiceClient::new(fixture.channel.clone())
        .create_policy(authed(
            &token,
            CreatePolicyRequest {
                project: Some(project.clone()),
                name: "approval".into(),
                policy_type: PolicyType::ExternalApproval as i32,
                config: Some(create_policy_request::Config::ExternalApproval(
                    ExternalApprovalConfig {
                        target_environment: environment.into(),
                        required_approvals: 1,
                        approvers: Vec::new(),
                    },
                )),
            },
        ))
        .await
        .expect("outsider approval policy");
    Outsider { token, project }
}

fn a_signal(intent: &Intent, organisation: &str, project: &str) -> ReportSignalRequest {
    ReportSignalRequest {
        release_intent_id: intent.release_intent_id.clone(),
        release_id: uuid::Uuid::now_v7().to_string(),
        organisation: organisation.into(),
        project: project.into(),
        signal: Some(Signal {
            name: "smoke".into(),
            status: HealthStatus::Healthy as i32,
            detail: String::new(),
            destination: intent.destination.clone(),
            environment: intent.environment.clone(),
            observed_at: chrono::Utc::now().to_rfc3339(),
            reported_by: "test".into(),
        }),
    }
}

async fn rows_for_intent(fixture: &Fixture, table: &str, release_intent_id: &str) -> i64 {
    let query = match table {
        "release_signals" => "SELECT count(*) FROM release_signals WHERE release_intent_id = $1",
        "release_health_observations" => {
            "SELECT count(*) FROM release_health_observations WHERE release_intent_id = $1"
        }
        "approval_decisions" => {
            "SELECT count(*) FROM approval_decisions WHERE release_intent_id = $1"
        }
        other => panic!("no row count for {other}"),
    };
    sqlx::query_scalar(query)
        .bind(release_intent_id.parse::<uuid::Uuid>().expect("intent id"))
        .fetch_one(&fixture.db)
        .await
        .expect("count rows")
}

#[tokio::test(flavor = "multi_thread")]
async fn the_owning_organisation_reports_a_signal_on_its_intent() {
    let intent = a_released_intent().await;

    SignalServiceClient::new(intent.fixture.channel.clone())
        .report_signal(authed(
            &intent.token,
            a_signal(&intent, &intent.organisation, &intent.project),
        ))
        .await
        .expect("a member reports a signal on their own intent");
    assert_eq!(
        rows_for_intent(
            &intent.fixture,
            "release_signals",
            &intent.release_intent_id
        )
        .await,
        1
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn another_organisation_cannot_report_a_signal_on_the_intent() {
    let intent = a_released_intent().await;
    let other = an_outsider_with_an_approval_policy(&intent.fixture, &intent.environment).await;

    let err = SignalServiceClient::new(intent.fixture.channel.clone())
        .report_signal(authed(
            &other.token,
            a_signal(&intent, &other.project.organisation, &other.project.project),
        ))
        .await
        .expect_err("a signal from another org could open the intent's gate");
    assert_eq!(err.code(), tonic::Code::PermissionDenied, "{err:?}");
    assert_eq!(
        rows_for_intent(
            &intent.fixture,
            "release_signals",
            &intent.release_intent_id
        )
        .await,
        0
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn another_organisation_cannot_report_health_on_the_intent() {
    let intent = a_released_intent().await;
    let other = an_outsider_with_an_approval_policy(&intent.fixture, &intent.environment).await;

    let err = ReleaseHealthServiceClient::new(intent.fixture.channel.clone())
        .report_health(authed(
            &other.token,
            ReportHealthRequest {
                release_intent_id: intent.release_intent_id.clone(),
                release_id: uuid::Uuid::now_v7().to_string(),
                organisation: other.project.organisation.clone(),
                project: other.project.project.clone(),
                destination: intent.destination.clone(),
                environment: intent.environment.clone(),
                observation: Some(HealthObservation {
                    resources: vec![],
                    observed_at: chrono::Utc::now().to_rfc3339(),
                    status: HealthStatus::Unhealthy as i32,
                    message: "forged".into(),
                }),
            },
        ))
        .await
        .expect_err("another org must not overwrite the intent's health");
    assert_eq!(err.code(), tonic::Code::PermissionDenied, "{err:?}");
    assert_eq!(
        rows_for_intent(
            &intent.fixture,
            "release_health_observations",
            &intent.release_intent_id
        )
        .await,
        0
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn another_organisation_cannot_approve_reject_or_read_approvals_of_the_intent() {
    let intent = a_released_intent().await;
    let other = an_outsider_with_an_approval_policy(&intent.fixture, &intent.environment).await;
    let mut policies = PolicyServiceClient::new(intent.fixture.channel.clone());

    let err = policies
        .external_approve_release(authed(
            &other.token,
            ExternalApproveReleaseRequest {
                project: Some(other.project.clone()),
                release_intent_id: intent.release_intent_id.clone(),
                target_environment: intent.environment.clone(),
                comment: None,
                force_bypass: false,
            },
        ))
        .await
        .expect_err("another org's approval must not count toward the intent");
    assert_eq!(err.code(), tonic::Code::PermissionDenied, "{err:?}");

    let err = policies
        .external_reject_release(authed(
            &other.token,
            ExternalRejectReleaseRequest {
                project: Some(other.project.clone()),
                release_intent_id: intent.release_intent_id.clone(),
                target_environment: intent.environment.clone(),
                comment: Some("forged".into()),
            },
        ))
        .await
        .expect_err("another org must not reject the intent");
    assert_eq!(err.code(), tonic::Code::PermissionDenied, "{err:?}");

    assert_eq!(
        rows_for_intent(
            &intent.fixture,
            "approval_decisions",
            &intent.release_intent_id
        )
        .await,
        0
    );

    let err = policies
        .get_external_approval_state(authed(
            &other.token,
            GetExternalApprovalStateRequest {
                project: Some(other.project.clone()),
                release_intent_id: intent.release_intent_id.clone(),
                target_environment: intent.environment.clone(),
            },
        ))
        .await
        .expect_err("another org must not read the intent's approvals");
    assert_eq!(err.code(), tonic::Code::PermissionDenied, "{err:?}");

    let err = policies
        .evaluate_policies(authed(
            &other.token,
            EvaluatePoliciesRequest {
                project: Some(other.project.clone()),
                target_environment: intent.environment.clone(),
                branch: None,
                release_intent_id: Some(intent.release_intent_id.clone()),
            },
        ))
        .await
        .expect_err("another org must not evaluate against the intent's approvals");
    assert_eq!(err.code(), tonic::Code::PermissionDenied, "{err:?}");
}

#[tokio::test(flavor = "multi_thread")]
async fn the_owning_organisation_reports_health_and_reads_approvals_of_its_intent() {
    let intent = a_released_intent().await;
    let own_project = Project {
        organisation: intent.organisation.clone(),
        project: intent.project.clone(),
        readme: String::new(),
        description: String::new(),
        metadata: Some(Default::default()),
    };

    ReleaseHealthServiceClient::new(intent.fixture.channel.clone())
        .report_health(authed(
            &intent.token,
            ReportHealthRequest {
                release_intent_id: intent.release_intent_id.clone(),
                release_id: uuid::Uuid::now_v7().to_string(),
                organisation: intent.organisation.clone(),
                project: intent.project.clone(),
                destination: intent.destination.clone(),
                environment: intent.environment.clone(),
                observation: Some(HealthObservation {
                    resources: vec![],
                    observed_at: chrono::Utc::now().to_rfc3339(),
                    status: HealthStatus::Healthy as i32,
                    message: String::new(),
                }),
            },
        ))
        .await
        .expect("a member reports health on their own intent");

    let mut policies = PolicyServiceClient::new(intent.fixture.channel.clone());
    policies
        .create_policy(authed(
            &intent.token,
            CreatePolicyRequest {
                project: Some(own_project.clone()),
                name: "main-only".into(),
                policy_type: PolicyType::BranchRestriction as i32,
                config: Some(create_policy_request::Config::BranchRestriction(
                    BranchRestrictionConfig {
                        target_environment: intent.environment.clone(),
                        branch_pattern: "^main$".into(),
                    },
                )),
            },
        ))
        .await
        .expect("create a branch policy");
    let id: uuid::Uuid = intent.release_intent_id.parse().unwrap();
    for (recorded, supplied, expected) in [
        (Some("main"), None, true),
        (Some("feature/review"), Some("main"), false),
        (None, Some("main"), false),
    ] {
        sqlx::query(
            "UPDATE annotations a SET ref = jsonb_set(ref, '{commit_branch}', $2)
             FROM release_intents i WHERE i.id=$1 AND a.id=i.annotation_id",
        )
        .bind(id)
        .bind(serde_json::json!(recorded))
        .execute(&intent.fixture.db)
        .await
        .unwrap();
        let evaluation = policies
            .evaluate_policies(authed(
                &intent.token,
                EvaluatePoliciesRequest {
                    project: Some(own_project.clone()),
                    target_environment: intent.environment.clone(),
                    branch: supplied.map(str::to_owned),
                    release_intent_id: Some(intent.release_intent_id.clone()),
                },
            ))
            .await
            .expect("a member evaluates policies for their own intent")
            .into_inner();
        assert_eq!(evaluation.evaluations.len(), 1);
        assert_eq!(evaluation.evaluations[0].passed, expected, "{recorded:?}");
    }

    let err = policies
        .get_external_approval_state(authed(
            &intent.token,
            GetExternalApprovalStateRequest {
                project: Some(own_project),
                release_intent_id: intent.release_intent_id.clone(),
                target_environment: intent.environment.clone(),
            },
        ))
        .await
        .expect_err("the project has no approval policy");
    assert_eq!(err.code(), tonic::Code::NotFound, "{err:?}");
    assert!(err.message().contains("approval policy"), "{err:?}");
}
