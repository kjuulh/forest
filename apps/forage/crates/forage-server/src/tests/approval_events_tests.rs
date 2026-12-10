use std::collections::HashMap;
use std::sync::Mutex;

use forage_core::integrations::approvals::{Approval, ApprovalHandler, ApprovalSource};
use forage_core::integrations::{Integration, IntegrationConfig, IntegrationType};

use super::*;

#[test]
fn the_dm_allow_list_is_forest_user_ids() {
    assert!(parse_dm_users("").unwrap().is_empty());
    assert!(parse_dm_users(" , ").unwrap().is_empty());
    let users = parse_dm_users(
        "0193A9F0-0000-7000-8000-00000000AAAA, 0193a9f0-0000-7000-8000-00000000bbbb",
    )
    .unwrap();
    assert_eq!(users.len(), 2);
    assert!(users.contains("0193a9f0-0000-7000-8000-00000000aaaa"));
    assert!(parse_dm_users("kjuulh").is_err());
}

#[test]
fn the_approval_subscription_takes_only_approvals() {
    assert_eq!(
        (
            APPROVAL_DURABLE_SUBSCRIPTION.from_latest,
            crate::integration_events::INTEGRATION_SUBSCRIPTION.from_latest
        ),
        (true, false),
        "approvals skip history; integration events replay it"
    );
    let ours = forage_grpc::EventSubscription {
        name: "forage-approvals".into(),
        status: "active".into(),
        resource_types: vec!["approval".into()],
        ..Default::default()
    };
    assert!(APPROVAL_DURABLE_SUBSCRIPTION.is_ours(&ours));
    for broken in [
        forage_grpc::EventSubscription {
            actions: vec!["requested".into()],
            ..ours.clone()
        },
        forage_grpc::EventSubscription {
            status: "paused".into(),
            ..ours.clone()
        },
        forage_grpc::EventSubscription {
            resource_types: vec!["integration_event".into()],
            ..ours.clone()
        },
    ] {
        assert!(
            !APPROVAL_DURABLE_SUBSCRIPTION.is_ours(&broken),
            "{broken:?}"
        );
    }
}

fn slack(org: &str, enabled: bool, team_id: &str, access_token: &str) -> Integration {
    Integration {
        id: format!("{org}-{team_id}"),
        organisation: org.into(),
        integration_type: IntegrationType::Slack,
        name: "slack".into(),
        config: IntegrationConfig::Slack {
            team_id: team_id.into(),
            team_name: String::new(),
            channel_id: String::new(),
            channel_name: String::new(),
            access_token: access_token.into(),
            webhook_url: String::new(),
        },
        enabled,
        created_by: String::new(),
        created_at: String::new(),
        updated_at: String::new(),
        api_token: None,
    }
}

#[test]
fn only_organisations_with_a_working_slack_bot_are_followed() {
    let orgs = slack_organisations([
        slack("bot", true, "T1", "xoxb-1"),
        slack("paused", false, "T2", "xoxb-2"),
        slack("webhook-only", true, "", ""),
        slack("no-token", true, "T3", ""),
    ]);
    assert_eq!(orgs, HashSet::from(["bot".to_string()]));
}

struct OneApproval(Option<Approval>, bool);

#[async_trait::async_trait]
impl ApprovalSource for OneApproval {
    async fn get_approval(&self, _: &str, _: &str) -> Result<Option<Approval>, String> {
        if self.1 {
            return Err("forest is down".into());
        }
        Ok(self.0.clone())
    }
}

#[derive(Default)]
struct Recorded(Mutex<Vec<(&'static str, String)>>, bool);

#[async_trait::async_trait]
impl ApprovalHandler for Recorded {
    async fn requested(&self, a: &Approval) -> Result<(), String> {
        if self.1 {
            return Err("slack is down".into());
        }
        self.0.lock().unwrap().push(("requested", a.id.clone()));
        Ok(())
    }
    async fn resolved(&self, a: &Approval) -> Result<(), String> {
        self.0.lock().unwrap().push(("resolved", a.id.clone()));
        Ok(())
    }
}

const AUTHOR: &str = "0193a9f0-0000-7000-8000-00000000aaaa";

fn allowed() -> HashSet<String> {
    HashSet::from([AUTHOR.to_string()])
}

fn approval(status: &str, requested_at: chrono::DateTime<chrono::Utc>) -> Approval {
    Approval {
        id: "i/plan/plan-prod".into(),
        organisation: "understory".into(),
        project: "agent-gateway".into(),
        kind: "plan".into(),
        release_intent_id: "i".into(),
        stage_id: "plan-prod".into(),
        environment: "prod".into(),
        release_slug: "calm-otter".into(),
        status: status.into(),
        close_reason: String::new(),
        resolved_by: String::new(),
        requested_at: requested_at.to_rfc3339(),
        author_user_id: AUTHOR.into(),
        author_attribution: "actor".into(),
    }
}

fn event(action: &str) -> forage_grpc::OrgEvent {
    forage_grpc::OrgEvent {
        sequence: 1,
        organisation: "understory".into(),
        resource_type: "approval".into(),
        action: action.into(),
        resource_id: "i/plan/plan-prod".into(),
        metadata: HashMap::new(),
        ..Default::default()
    }
}

#[tokio::test]
async fn events_reach_the_handler_only_when_triage_lets_them() {
    let now = chrono::Utc::now();
    let handler = Recorded::default();
    let fresh = OneApproval(Some(approval("open", now)), false);
    let stale = OneApproval(
        Some(approval("open", now - chrono::Duration::days(2))),
        false,
    );
    let closed = OneApproval(
        Some(approval("closed", now - chrono::Duration::days(2))),
        false,
    );

    handle_event(
        &fresh,
        &allowed(),
        &handler,
        "understory",
        &event("requested"),
    )
    .await
    .unwrap();
    handle_event(
        &stale,
        &allowed(),
        &handler,
        "understory",
        &event("requested"),
    )
    .await
    .unwrap();
    handle_event(
        &closed,
        &allowed(),
        &handler,
        "understory",
        &event("closed"),
    )
    .await
    .unwrap();

    assert_eq!(
        handler.0.lock().unwrap().as_slice(),
        [
            ("requested", "i/plan/plan-prod".to_string()),
            ("resolved", "i/plan/plan-prod".to_string())
        ]
    );
}

#[tokio::test]
async fn forest_being_unavailable_leaves_the_event_unacknowledged() {
    let down = OneApproval(None, true);
    let handler = Recorded::default();
    assert!(
        handle_event(
            &down,
            &allowed(),
            &handler,
            "understory",
            &event("requested")
        )
        .await
        .is_err()
    );
    assert!(handler.0.lock().unwrap().is_empty());
}

#[tokio::test]
async fn a_failing_handler_fails_the_event_so_it_is_retried() {
    let fresh = OneApproval(Some(approval("open", chrono::Utc::now())), false);
    let failing = Recorded(Mutex::default(), true);
    assert!(
        handle_event(
            &fresh,
            &allowed(),
            &failing,
            "understory",
            &event("requested")
        )
        .await
        .is_err()
    );
}

#[tokio::test]
async fn the_slack_messenger_posts_edits_and_deletes_a_dm() {
    use forage_core::integrations::approval_dm::{DmMessage, SlackMessenger};

    let fake = crate::test_providers::FakeProviders::start().await;
    let slack = SlackMessages::new(fake.slack_api());
    let message = DmMessage {
        text: "Approval needed".into(),
        blocks: vec![],
    };

    let (channel, ts) = slack.post("xoxb", "UKASPER", &message).await.unwrap();
    assert_eq!(
        (channel.as_str(), ts.as_str()),
        ("UKASPER", "1700000000.000001")
    );
    slack.update("xoxb", &channel, &ts, &message).await.unwrap();
    slack.delete("xoxb", &channel, &ts).await.unwrap();
    {
        let st = fake.state.lock().unwrap();
        assert_eq!(st.updated, [(channel.clone(), ts.clone())]);
        assert_eq!(st.deleted, [(channel.clone(), ts.clone())]);
    }

    fake.state.lock().unwrap().rate_limit_next = 1;
    let err = slack.post("xoxb", "UKASPER", &message).await.unwrap_err();
    assert!(err.contains("ratelimited"), "{err}");
    fake.state.lock().unwrap().post_error = Some("channel_not_found".into());
    let err = slack.post("xoxb", "UKASPER", &message).await.unwrap_err();
    assert_eq!(err, "slack chat.postMessage: channel_not_found");
}
