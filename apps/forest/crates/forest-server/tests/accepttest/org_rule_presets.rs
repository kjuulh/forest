//! A rule set is a preset: projects carrying its tags get its triggers, and a
//! project can still override one of them.

use forest_grpc_interface::org_rule_set_service_client::OrgRuleSetServiceClient;
use forest_grpc_interface::trigger_service_client::TriggerServiceClient;
use forest_grpc_interface::*;
use tonic::metadata::MetadataValue;

use crate::accepttest::fixtures::{Fixture, fixture};

const PRESET_TAG: &str = "data-service";
const TRIGGER: &str = "deploy-main-via-pipeline";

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
}

async fn an_org() -> Org {
    let fx = fixture().await.unwrap();
    let r = fx
        .users()
        .register(RegisterRequest {
            username: format!("presets-{}", uuid::Uuid::now_v7()),
            email: format!("{}@test.com", uuid::Uuid::now_v7()),
            password: "TestPassword123!".into(),
        })
        .await
        .expect("register")
        .into_inner();
    let token = r.tokens.unwrap().access_token;
    let name = format!("presets-org-{}", uuid::Uuid::now_v7());
    fx.organisations()
        .create_organisation(authed(
            &token,
            CreateOrganisationRequest { name: name.clone() },
        ))
        .await
        .expect("create org");
    Org { fx, name, token }
}

impl Org {
    fn project(&self, project: &str) -> Project {
        Project {
            organisation: self.name.clone(),
            project: project.into(),
            ..Default::default()
        }
    }

    async fn a_project(&self, project: &str, tags: &[&str]) {
        self.fx
            .releases()
            .create_project(authed(
                &self.token,
                CreateProjectRequest {
                    organisation: self.name.clone(),
                    project: project.into(),
                },
            ))
            .await
            .expect("create project");
        self.tag(project, tags).await;
    }

    async fn tag(&self, project: &str, tags: &[&str]) {
        self.fx
            .releases()
            .update_project(authed(
                &self.token,
                UpdateProjectRequest {
                    organisation: self.name.clone(),
                    project: project.into(),
                    metadata: Some(ProjectMetadata {
                        tags: tags.iter().map(|t| t.to_string()).collect(),
                        ..Default::default()
                    }),
                    ..Default::default()
                },
            ))
            .await
            .expect("update project");
    }

    async fn preset(&self, branch_pattern: &str) {
        let rule_set = OrgRuleSet {
            organisation: self.name.clone(),
            name: PRESET_TAG.into(),
            enabled: true,
            selector: Some(ProjectSelector {
                tags: vec![PRESET_TAG.into()],
                ..Default::default()
            }),
            triggers: vec![OrgTriggerRule {
                name: TRIGGER.into(),
                enabled: true,
                branch_pattern: Some(branch_pattern.into()),
                source_type_pattern: Some("^ci$".into()),
                use_pipeline: true,
                ..Default::default()
            }],
            ..Default::default()
        };
        let mut client = OrgRuleSetServiceClient::new(self.fx.channel.clone());
        let existing = client
            .list_org_rule_sets(authed(
                &self.token,
                ListOrgRuleSetsRequest {
                    organisation: self.name.clone(),
                },
            ))
            .await
            .expect("list rule sets")
            .into_inner()
            .rule_sets;
        if existing.is_empty() {
            client
                .create_org_rule_set(authed(
                    &self.token,
                    CreateOrgRuleSetRequest {
                        rule_set: Some(rule_set),
                    },
                ))
                .await
                .expect("create rule set");
        } else {
            client
                .update_org_rule_set(authed(
                    &self.token,
                    UpdateOrgRuleSetRequest {
                        rule_set: Some(rule_set),
                    },
                ))
                .await
                .expect("update rule set");
        }
    }

    fn triggers(&self) -> TriggerServiceClient<tonic::transport::Channel> {
        TriggerServiceClient::new(self.fx.channel.clone())
    }

    /// The branch pattern of the project's preset-named trigger, if it has one.
    async fn trigger_branch(&self, project: &str) -> Option<String> {
        self.triggers()
            .list_triggers(authed(
                &self.token,
                ListTriggersRequest {
                    project: Some(self.project(project)),
                },
            ))
            .await
            .expect("list triggers")
            .into_inner()
            .triggers
            .into_iter()
            .find(|t| t.name == TRIGGER)
            .map(|t| t.branch_pattern.unwrap_or_default())
    }

    async fn override_branch(&self, project: &str, branch_pattern: &str) {
        self.triggers()
            .update_trigger(authed(
                &self.token,
                UpdateTriggerRequest {
                    project: Some(self.project(project)),
                    name: TRIGGER.into(),
                    branch_pattern: Some(branch_pattern.into()),
                    ..Default::default()
                },
            ))
            .await
            .expect("update trigger");
    }

    async fn delete_trigger(&self, project: &str) {
        self.triggers()
            .delete_trigger(authed(
                &self.token,
                DeleteTriggerRequest {
                    project: Some(self.project(project)),
                    name: TRIGGER.into(),
                },
            ))
            .await
            .expect("delete trigger");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_preset_applies_to_projects_with_its_tag_only() {
    let org = an_org().await;
    org.a_project("tagged", &[PRESET_TAG]).await;
    org.a_project("untagged", &[]).await;

    org.preset("^main$").await;

    assert_eq!(
        org.trigger_branch("tagged").await.as_deref(),
        Some("^main$")
    );
    assert_eq!(org.trigger_branch("untagged").await, None);

    org.a_project("tagged-later", &[]).await;
    org.tag("tagged-later", &[PRESET_TAG]).await;
    assert_eq!(
        org.trigger_branch("tagged-later").await.as_deref(),
        Some("^main$"),
        "a project that gains the tag gets the preset"
    );

    org.tag("tagged-later", &[]).await;
    assert_eq!(
        org.trigger_branch("tagged-later").await,
        None,
        "a project that drops the tag loses the preset's trigger"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_project_overrides_a_preset_by_editing_it_and_reverts_by_deleting_it() {
    let org = an_org().await;
    org.a_project("service", &[PRESET_TAG]).await;
    org.a_project("follower", &[PRESET_TAG]).await;
    org.preset("^main$").await;

    org.override_branch("service", "^hotfix$").await;
    org.preset("^release$").await;

    assert_eq!(
        org.trigger_branch("service").await.as_deref(),
        Some("^hotfix$"),
        "an edited trigger is the project's override; the preset leaves it alone"
    );
    assert_eq!(
        org.trigger_branch("follower").await.as_deref(),
        Some("^release$"),
        "projects without an override follow the preset"
    );

    org.delete_trigger("service").await;
    assert_eq!(
        org.trigger_branch("service").await.as_deref(),
        Some("^release$"),
        "deleting the override brings the preset's trigger back"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_projects_own_trigger_with_the_presets_name_is_kept() {
    let org = an_org().await;
    org.a_project("own", &[]).await;
    org.triggers()
        .create_trigger(authed(
            &org.token,
            CreateTriggerRequest {
                project: Some(org.project("own")),
                name: TRIGGER.into(),
                branch_pattern: Some("^trunk$".into()),
                use_pipeline: true,
                ..Default::default()
            },
        ))
        .await
        .expect("create trigger");

    org.tag("own", &[PRESET_TAG]).await;
    org.preset("^main$").await;

    assert_eq!(
        org.trigger_branch("own").await.as_deref(),
        Some("^trunk$"),
        "a trigger the project made itself is already an override"
    );
}
