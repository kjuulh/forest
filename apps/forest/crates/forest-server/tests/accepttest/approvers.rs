use forest_grpc_interface::org_rule_set_service_client::OrgRuleSetServiceClient;
use forest_grpc_interface::policy_service_client::PolicyServiceClient;
use forest_grpc_interface::*;
use tonic::metadata::MetadataValue;

use crate::accepttest::fixtures::{Fixture, fixture};

fn authed<T>(token: &str, inner: T) -> tonic::Request<T> {
    let mut req = tonic::Request::new(inner);
    let val: MetadataValue<_> = format!("Bearer {token}").parse().expect("valid metadata");
    req.metadata_mut().insert("authorization", val);
    req
}

struct Org {
    fx: Fixture,
    name: String,
    token: String,
    member: String,
    outsider: String,
}

async fn register(fx: &Fixture, prefix: &str) -> (String, String) {
    let username = format!("{prefix}-{}", uuid::Uuid::now_v7());
    let r = fx
        .users()
        .register(RegisterRequest {
            username: username.clone(),
            email: format!("{}@test.com", uuid::Uuid::now_v7()),
            password: "TestPassword123!".into(),
        })
        .await
        .expect("register")
        .into_inner();
    (username, r.tokens.unwrap().access_token)
}

async fn an_org_with_a_member() -> Org {
    let fx = fixture().await.unwrap();
    let (_, token) = register(&fx, "approvers-owner").await;
    let (member, _) = register(&fx, "approvers-member").await;
    let (outsider, _) = register(&fx, "approvers-outsider").await;
    let name = format!("approvers-org-{}", uuid::Uuid::now_v7());
    fx.organisations()
        .create_organisation(authed(
            &token,
            CreateOrganisationRequest { name: name.clone() },
        ))
        .await
        .expect("create org");
    sqlx::query(
        "INSERT INTO organisation_members (organisation_id, user_id, role)
         SELECT o.id, u.id, 'member' FROM organisations o, users u
         WHERE o.name = $1 AND u.username = $2",
    )
    .bind(&name)
    .bind(&member)
    .execute(&fx.db)
    .await
    .expect("add member");
    fx.releases()
        .create_project(authed(
            &token,
            CreateProjectRequest {
                organisation: name.clone(),
                project: "svc".into(),
            },
        ))
        .await
        .expect("create project");
    Org {
        fx,
        name,
        token,
        member,
        outsider,
    }
}

impl Org {
    fn project(&self) -> Project {
        Project {
            organisation: self.name.clone(),
            project: "svc".into(),
            ..Default::default()
        }
    }

    fn policies(&self) -> PolicyServiceClient<tonic::transport::Channel> {
        PolicyServiceClient::new(self.fx.channel.clone())
    }

    async fn create_pipeline(
        &self,
        name: &str,
        approvers: &[&str],
    ) -> Result<ReleasePipeline, tonic::Status> {
        self.fx
            .release_pipelines()
            .create_release_pipeline(authed(
                &self.token,
                CreateReleasePipelineRequest {
                    project: Some(self.project()),
                    name: name.into(),
                    stages: plan_stages(approvers),
                },
            ))
            .await
            .map(|r| r.into_inner().pipeline.expect("pipeline"))
    }

    async fn create_approval_policy(
        &self,
        name: &str,
        approvers: &[&str],
    ) -> Result<Policy, tonic::Status> {
        self.policies()
            .create_policy(authed(
                &self.token,
                CreatePolicyRequest {
                    project: Some(self.project()),
                    name: name.into(),
                    policy_type: PolicyType::ExternalApproval as i32,
                    config: Some(create_policy_request::Config::ExternalApproval(
                        ExternalApprovalConfig {
                            target_environment: "prod".into(),
                            required_approvals: 1,
                            approvers: owned(approvers),
                        },
                    )),
                },
            ))
            .await
            .map(|r| r.into_inner().policy.expect("policy"))
    }
}

fn owned(names: &[&str]) -> Vec<String> {
    names.iter().map(|n| n.to_string()).collect()
}

fn plan_stages(approvers: &[&str]) -> Vec<PipelineStage> {
    vec![PipelineStage {
        id: "plan-prod".into(),
        depends_on: vec![],
        config: Some(pipeline_stage::Config::Plan(PlanStageConfig {
            environment: "prod".into(),
            approvers: owned(approvers),
            ..Default::default()
        })),
    }]
}

fn plan_approvers(stages: &[PipelineStage]) -> Vec<String> {
    stages
        .iter()
        .find_map(|s| match &s.config {
            Some(pipeline_stage::Config::Plan(p)) => Some(p.approvers.clone()),
            _ => None,
        })
        .expect("plan stage")
}

fn policy_approvers(policy: &Policy) -> Vec<String> {
    match &policy.config {
        Some(policy::Config::ExternalApproval(c)) => c.approvers.clone(),
        other => panic!("expected an approval policy, got {other:?}"),
    }
}

fn assert_unknown(err: tonic::Status, name: &str) {
    assert_eq!(err.code(), tonic::Code::InvalidArgument, "{err:?}");
    assert!(
        err.message().contains(&format!("'{name}'")) && err.message().contains("not a member"),
        "{}",
        err.message()
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_plan_stage_keeps_its_approvers_and_refuses_a_non_member() {
    let org = an_org_with_a_member().await;

    let pipeline = org
        .create_pipeline("named", &[&org.member, "admins"])
        .await
        .expect("members and admins are accepted");
    assert_eq!(
        plan_approvers(&pipeline.stages),
        [org.member.clone(), "admins".into()]
    );

    let listed = org
        .fx
        .release_pipelines()
        .list_release_pipelines(authed(
            &org.token,
            ListReleasePipelinesRequest {
                project: Some(org.project()),
            },
        ))
        .await
        .expect("list")
        .into_inner()
        .pipelines;
    let named = listed.iter().find(|p| p.name == "named").expect("listed");
    assert_eq!(
        plan_approvers(&named.stages),
        [org.member.clone(), "admins".into()]
    );

    let err = org
        .create_pipeline("outsider", &[&org.outsider])
        .await
        .expect_err("a non-member is refused");
    assert_unknown(err, &org.outsider);

    let err = org
        .fx
        .release_pipelines()
        .update_release_pipeline(authed(
            &org.token,
            UpdateReleasePipelineRequest {
                project: Some(org.project()),
                name: "named".into(),
                enabled: None,
                stages: plan_stages(&["nobody-by-that-name"]),
                update_stages: true,
            },
        ))
        .await
        .expect_err("an update naming an unknown user is refused");
    assert_unknown(err, "nobody-by-that-name");
}

#[tokio::test(flavor = "multi_thread")]
async fn an_approval_policy_keeps_its_approvers_and_refuses_a_non_member() {
    let org = an_org_with_a_member().await;

    let policy = org
        .create_approval_policy("prod-approval", &[&org.member])
        .await
        .expect("a member is accepted");
    assert_eq!(policy_approvers(&policy), std::slice::from_ref(&org.member));

    let err = org
        .create_approval_policy("outsider-approval", &[&org.outsider])
        .await
        .expect_err("a non-member is refused");
    assert_unknown(err, &org.outsider);

    let err = org
        .policies()
        .update_policy(authed(
            &org.token,
            UpdatePolicyRequest {
                project: Some(org.project()),
                name: "prod-approval".into(),
                enabled: None,
                config: Some(update_policy_request::Config::ExternalApproval(
                    ExternalApprovalConfig {
                        target_environment: "prod".into(),
                        required_approvals: 1,
                        approvers: vec![org.member.clone(), org.member.clone()],
                    },
                )),
            },
        ))
        .await
        .expect_err("a duplicate is refused");
    assert_eq!(err.code(), tonic::Code::InvalidArgument, "{err:?}");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_preset_carries_approvers_into_the_project_and_refuses_a_non_member() {
    let org = an_org_with_a_member().await;
    let rule_set = |approver: &str| OrgRuleSet {
        organisation: org.name.clone(),
        name: "approvers".into(),
        enabled: true,
        selector: Some(ProjectSelector {
            include_projects: vec!["svc".into()],
            ..Default::default()
        }),
        policies: vec![OrgPolicyRule {
            name: "preset-approval".into(),
            enabled: true,
            policy_type: PolicyType::ExternalApproval as i32,
            config: Some(org_policy_rule::Config::ExternalApproval(
                ExternalApprovalConfig {
                    target_environment: "prod".into(),
                    required_approvals: 1,
                    approvers: vec![approver.into()],
                },
            )),
        }],
        release_pipelines: vec![OrgReleasePipelineRule {
            name: "preset-pipeline".into(),
            enabled: true,
            stages: plan_stages(&[approver]),
        }],
        ..Default::default()
    };
    let mut client = OrgRuleSetServiceClient::new(org.fx.channel.clone());

    let err = client
        .create_org_rule_set(authed(
            &org.token,
            CreateOrgRuleSetRequest {
                rule_set: Some(rule_set(&org.outsider)),
            },
        ))
        .await
        .expect_err("a non-member is refused");
    assert_unknown(err, &org.outsider);

    let created = client
        .create_org_rule_set(authed(
            &org.token,
            CreateOrgRuleSetRequest {
                rule_set: Some(rule_set(&org.member)),
            },
        ))
        .await
        .expect("a member is accepted")
        .into_inner()
        .rule_set
        .expect("rule set");
    assert_eq!(
        plan_approvers(&created.release_pipelines[0].stages),
        std::slice::from_ref(&org.member)
    );

    let pipelines = org
        .fx
        .release_pipelines()
        .list_release_pipelines(authed(
            &org.token,
            ListReleasePipelinesRequest {
                project: Some(org.project()),
            },
        ))
        .await
        .expect("list")
        .into_inner()
        .pipelines;
    let pipeline = pipelines
        .iter()
        .find(|p| p.name == "preset-pipeline")
        .expect("materialised pipeline");
    assert_eq!(
        plan_approvers(&pipeline.stages),
        std::slice::from_ref(&org.member)
    );

    let policies = org
        .policies()
        .list_policies(authed(
            &org.token,
            ListPoliciesRequest {
                project: Some(org.project()),
            },
        ))
        .await
        .expect("list policies")
        .into_inner()
        .policies;
    let policy = policies
        .iter()
        .find(|p| p.name == "preset-approval")
        .expect("materialised policy");
    assert_eq!(policy_approvers(policy), std::slice::from_ref(&org.member));
}
