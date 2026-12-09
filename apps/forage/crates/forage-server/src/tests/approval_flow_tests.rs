use std::collections::{HashMap, HashSet};

use forage_core::auth::UserEmail;
use forage_core::integrations::approval_dm::ApprovalDms;
use forage_core::integrations::baseline::SlackBaseline;
use forage_core::integrations::direct::{RecipientDirectory, RecipientProfile};
use forage_core::integrations::{
    CreateIntegrationInput, InMemoryIntegrationStore, IntegrationConfig, IntegrationStore,
    IntegrationType,
};

use crate::approval_events::{
    APPROVAL_DURABLE_SUBSCRIPTION, ForestApprovals, SlackMessages, handle_event,
};
use crate::test_forest::FakeForest;
use crate::test_providers::FakeProviders;

const ORG: &str = "acme";
const KASPER: &str = "0193a9f0-0000-7000-8000-00000000aaaa";
const ID: &str = "0193a9f0-0000-7000-8000-000000000000/plan/plan-prod";

struct Members;

#[async_trait::async_trait]
impl RecipientDirectory for Members {
    async fn member(&self, org: &str, user_id: &str) -> Result<Option<RecipientProfile>, String> {
        Ok((org == ORG && user_id == KASPER).then(|| RecipientProfile {
            user_id: KASPER.into(),
            username: "hermansen".into(),
            emails: vec![UserEmail {
                email: "kasper@acme.io".into(),
                verified: true,
            }],
            github_user_ids: vec![],
        }))
    }

    async fn slack_preferences(&self, _: &str) -> Result<HashMap<String, bool>, String> {
        Ok(HashMap::new())
    }
}

async fn slack_workspace() -> InMemoryIntegrationStore {
    let store = InMemoryIntegrationStore::new();
    let i = store
        .create_integration(&CreateIntegrationInput {
            organisation: ORG.into(),
            integration_type: IntegrationType::Slack,
            name: "slack".into(),
            config: IntegrationConfig::Slack {
                team_id: "T1".into(),
                team_name: "Acme".into(),
                channel_id: "C1".into(),
                channel_name: "#deploys".into(),
                access_token: "xoxb-acme".into(),
                webhook_url: String::new(),
            },
            created_by: "admin".into(),
        })
        .await
        .unwrap();
    store
        .upsert_slack_baseline(&SlackBaseline {
            directory_mapping: true,
            ..SlackBaseline::legacy(&i.id, &[])
        })
        .await
        .unwrap();
    store
}

fn approval(status: &str) -> forage_grpc::Approval {
    forage_grpc::Approval {
        id: ID.into(),
        organisation: ORG.into(),
        project: "web".into(),
        kind: "plan".into(),
        stage_id: "plan-prod".into(),
        environment: "prod".into(),
        release_slug: "calm-otter".into(),
        status: status.into(),
        resolved_by: match status {
            "approved" | "rejected" => "kjuulh".into(),
            _ => String::new(),
        },
        requested_at: chrono::Utc::now().to_rfc3339(),
        author_user_id: KASPER.into(),
        author_attribution: "actor".into(),
        ..Default::default()
    }
}

fn event(sequence: i64, resource_type: &str, action: &str) -> forage_grpc::OrgEvent {
    forage_grpc::OrgEvent {
        sequence,
        organisation: ORG.into(),
        resource_type: resource_type.into(),
        action: action.into(),
        resource_id: ID.into(),
        ..Default::default()
    }
}

struct Flow {
    forest: FakeForest,
    slack: FakeProviders,
    store: InMemoryIntegrationStore,
    approvals: ForestApprovals,
    messages: SlackMessages,
}

impl Flow {
    async fn start() -> (
        Self,
        tokio::sync::mpsc::UnboundedSender<forage_grpc::OrgEvent>,
    ) {
        let (forest, events) = FakeForest::start().await;
        let slack = FakeProviders::start().await;
        slack.add_slack_user("kasper@acme.io", "UKASPER", "T1");
        let flow = Self {
            approvals: ForestApprovals {
                grpc: std::sync::Arc::new(forest.grpc.clone()),
                service_token: "svc".into(),
            },
            messages: SlackMessages::new(slack.slack_api()),
            store: slack_workspace().await,
            forest,
            slack,
        };
        (flow, events)
    }

    async fn consume(&self, allowed: &HashSet<String>) -> Result<(), String> {
        let directory = self.slack.slack_api();
        let dms = ApprovalDms {
            store: &self.store,
            recipients: Some(&Members),
            directory: Some(&directory),
            deliveries: &self.approvals,
            approvals: &self.approvals,
            slack: &self.messages,
            forage_url: "https://forest.example",
        };
        let dms = &dms;
        APPROVAL_DURABLE_SUBSCRIPTION
            .consume(&self.forest.grpc, "svc", ORG, |e| async move {
                handle_event(&self.approvals, allowed, dms, ORG, &e).await
            })
            .await
    }
}

fn kasper() -> HashSet<String> {
    HashSet::from([KASPER.to_string()])
}

#[tokio::test]
async fn a_request_dms_the_author_and_approving_edits_that_dm() {
    let (flow, events) = Flow::start().await;
    flow.forest.set_approval(approval("open"));
    let allowed = kasper();

    let drive = async {
        events.send(event(1, "approval", "requested")).unwrap();
        flow.forest.acknowledged(1).await;
        events.send(event(2, "approval", "requested")).unwrap();
        flow.forest.acknowledged(2).await;
        flow.forest.set_approval(approval("approved"));
        events.send(event(3, "approval", "approved")).unwrap();
        flow.forest.acknowledged(3).await;
        drop(events);
    };
    let (consumed, ()) = tokio::join!(flow.consume(&allowed), drive);
    consumed.unwrap();

    let created = flow.forest.state.lock().unwrap().created.clone();
    assert_eq!(created.len(), 1);
    assert_eq!(
        (
            created[0].name.as_str(),
            created[0].resource_types.as_slice(),
            created[0].from_latest
        ),
        (
            "forage-approvals",
            ["approval".to_string()].as_slice(),
            true
        ),
        "a new approval subscription skips the organisation's history"
    );
    let slack = flow.slack.state.lock().unwrap();
    assert_eq!(slack.lookups, ["kasper@acme.io"]);
    assert_eq!(
        slack.posted,
        [(
            "UKASPER".to_string(),
            "Approval needed: Plan to prod in web".to_string()
        )],
        "a second request event for the approval sends no second DM"
    );
    let notifications = flow.forest.state.lock().unwrap().notifications.clone();
    assert_eq!(notifications.len(), 1);
    let n = &notifications[0];
    assert_eq!(
        (
            n.recipient_user_id.as_str(),
            n.slack_team_id.as_str(),
            n.slack_channel.as_str(),
            n.slack_ts.as_str()
        ),
        (KASPER, "T1", "UKASPER", "1700000000.000001")
    );
    assert_eq!(
        slack.updated,
        [("UKASPER".to_string(), "1700000000.000001".to_string())]
    );
    assert_eq!(
        slack.update_bodies[0]["text"],
        "Approved by kjuulh: Plan to prod in web"
    );
    assert!(slack.deleted.is_empty());
    let has_review = |body: &serde_json::Value| {
        body["blocks"]
            .as_array()
            .unwrap()
            .iter()
            .any(|b| b["type"] == "actions")
    };
    assert!(has_review(&slack.post_bodies[0]));
    assert!(
        !has_review(&slack.update_bodies[0]),
        "a resolved approval has nothing to review"
    );
}

#[tokio::test]
async fn rejecting_edits_the_dm_to_say_who_rejected() {
    let (flow, events) = Flow::start().await;
    flow.forest.set_approval(approval("open"));
    let allowed = kasper();

    let drive = async {
        events.send(event(1, "approval", "requested")).unwrap();
        flow.forest.acknowledged(1).await;
        flow.forest.set_approval(approval("rejected"));
        events.send(event(2, "approval", "rejected")).unwrap();
        flow.forest.acknowledged(2).await;
        drop(events);
    };
    let (consumed, ()) = tokio::join!(flow.consume(&allowed), drive);
    consumed.unwrap();

    let slack = flow.slack.state.lock().unwrap();
    assert_eq!(slack.posted.len(), 1);
    assert_eq!(
        slack.updated,
        [("UKASPER".to_string(), "1700000000.000001".to_string())]
    );
    assert_eq!(
        slack.update_bodies[0]["text"],
        "Rejected by kjuulh: Plan to prod in web"
    );
}

#[tokio::test]
async fn an_author_off_the_allow_list_is_never_dmed_but_events_move_on() {
    let (flow, events) = Flow::start().await;
    flow.forest.set_approval(approval("open"));
    let nobody = HashSet::new();

    let drive = async {
        events.send(event(1, "approval", "requested")).unwrap();
        events.send(event(2, "release", "created")).unwrap();
        flow.forest.acknowledged(2).await;
        drop(events);
    };
    let (consumed, ()) = tokio::join!(flow.consume(&nobody), drive);
    consumed.unwrap();

    assert_eq!(flow.forest.state.lock().unwrap().acknowledged, [1, 2]);
    assert!(flow.forest.state.lock().unwrap().notifications.is_empty());
    let slack = flow.slack.state.lock().unwrap();
    assert!(slack.posted.is_empty());
    assert!(slack.lookups.is_empty());
}

#[tokio::test]
async fn a_closed_approval_is_not_dmed_when_its_request_arrives_late() {
    let (flow, events) = Flow::start().await;
    let mut closed = approval("closed");
    closed.close_reason = "superseded".into();
    flow.forest.set_approval(closed);
    let allowed = kasper();

    let drive = async {
        events.send(event(1, "approval", "requested")).unwrap();
        events.send(event(2, "approval", "closed")).unwrap();
        flow.forest.acknowledged(2).await;
        drop(events);
    };
    let (consumed, ()) = tokio::join!(flow.consume(&allowed), drive);
    consumed.unwrap();

    {
        let forest = flow.forest.state.lock().unwrap();
        assert_eq!(forest.acknowledged, [1, 2]);
        assert!(forest.notifications.is_empty());
    }
    let slack = flow.slack.state.lock().unwrap();
    assert!(slack.posted.is_empty());
    assert!(
        slack.updated.is_empty(),
        "a closure with no DM has nothing to edit"
    );
}

#[tokio::test]
async fn a_rate_limited_dm_is_sent_once_its_event_is_redelivered() {
    let (flow, events) = Flow::start().await;
    flow.forest.set_approval(approval("open"));
    flow.slack.state.lock().unwrap().rate_limit_next = 1;
    let allowed = kasper();

    events.send(event(1, "approval", "requested")).unwrap();
    drop(events);
    let err = flow.consume(&allowed).await.unwrap_err();

    assert!(err.contains("ratelimited"), "{err}");
    {
        let forest = flow.forest.state.lock().unwrap();
        assert!(forest.acknowledged.is_empty());
        assert!(forest.notifications.is_empty());
    }

    let events = flow.forest.next_stream();
    events.send(event(1, "approval", "requested")).unwrap();
    drop(events);
    flow.consume(&allowed).await.unwrap();

    assert_eq!(flow.forest.state.lock().unwrap().acknowledged, [1]);
    assert_eq!(flow.forest.state.lock().unwrap().notifications.len(), 1);
    assert_eq!(flow.slack.state.lock().unwrap().posted.len(), 1);
}

#[tokio::test]
async fn an_approval_subscription_with_other_filters_is_repaired_in_place() {
    let (forest, _events) = FakeForest::start().await;
    forest
        .state
        .lock()
        .unwrap()
        .subscriptions
        .push(forage_grpc::EventSubscription {
            name: "forage-approvals".into(),
            organisation: ORG.into(),
            resource_types: vec!["approval".into()],
            actions: vec!["requested".into()],
            status: "paused".into(),
            ..Default::default()
        });

    APPROVAL_DURABLE_SUBSCRIPTION
        .ensure(&forest.grpc, "svc", ORG)
        .await
        .unwrap();
    APPROVAL_DURABLE_SUBSCRIPTION
        .ensure(&forest.grpc, "svc", ORG)
        .await
        .unwrap();

    let st = forest.state.lock().unwrap();
    assert!(
        st.created.is_empty(),
        "recreating would start the cursor over"
    );
    assert_eq!(st.updated.len(), 1, "a repaired subscription is left alone");
    let sub = &st.subscriptions[0];
    assert_eq!(
        (sub.status.as_str(), sub.actions.is_empty()),
        ("active", true)
    );
}
