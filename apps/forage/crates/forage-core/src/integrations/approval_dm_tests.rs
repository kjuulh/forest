use std::collections::HashMap;
use std::sync::Mutex;

use super::*;
use crate::auth::UserEmail;
use crate::integrations::approvals::ApprovalSource;
use crate::integrations::baseline::SlackBaseline;
use crate::integrations::direct::{RecipientDirectory, RecipientProfile};
use crate::integrations::{
    CreateIntegrationInput, InMemoryIntegrationStore, IntegrationConfig, IntegrationStore,
    IntegrationType, SlackUserLink,
};

const KASPER: &str = "0193a9f0-0000-7000-8000-00000000aaaa";
const ID: &str = "0193a9f0-0000-7000-8000-000000000000/plan/plan-prod";

#[derive(Default)]
struct FakeForest {
    members: HashMap<String, RecipientProfile>,
    down: bool,
}

#[async_trait::async_trait]
impl RecipientDirectory for FakeForest {
    async fn member(&self, org: &str, user_id: &str) -> Result<Option<RecipientProfile>, String> {
        if self.down {
            return Err("forest is down".into());
        }
        Ok((org == "acme")
            .then(|| self.members.get(user_id).cloned())
            .flatten())
    }
    async fn slack_preferences(&self, _: &str) -> Result<HashMap<String, bool>, String> {
        Ok(HashMap::new())
    }
}

#[derive(Default)]
struct FakeDeliveries {
    stored: Mutex<Vec<Delivery>>,
    /// A delivery another replica recorded first.
    earlier: Option<Delivery>,
    down: bool,
    /// How many record calls fail before one succeeds.
    record_failures: Mutex<u32>,
    /// A record that fails after Forest kept it (or kept `earlier`), as a
    /// lost response does.
    lose_responses: bool,
    list_calls: Mutex<u32>,
    /// List calls from this one on fail.
    fail_list_from: Option<u32>,
}

#[async_trait::async_trait]
impl ApprovalDeliveries for FakeDeliveries {
    async fn delivered(&self, org: &str, approval_id: &str) -> Result<Vec<Delivery>, String> {
        assert_eq!((org, approval_id), ("acme", ID));
        if self.down {
            return Err("forest is down".into());
        }
        let mut calls = self.list_calls.lock().unwrap();
        *calls += 1;
        if self.fail_list_from.is_some_and(|from| *calls >= from) {
            return Err("forest is down".into());
        }
        Ok(self.stored.lock().unwrap().clone())
    }
    async fn record(&self, org: &str, approval_id: &str, d: &Delivery) -> Result<Delivery, String> {
        assert_eq!((org, approval_id), ("acme", ID));
        let mut failures = self.record_failures.lock().unwrap();
        if *failures > 0 {
            *failures -= 1;
            if self.lose_responses && self.stored.lock().unwrap().is_empty() {
                let kept = self.earlier.clone().unwrap_or_else(|| d.clone());
                self.stored.lock().unwrap().push(kept);
            }
            return Err("record approval notification: deadline exceeded".into());
        }
        let mut stored = self.stored.lock().unwrap();
        if let Some(kept) = stored
            .iter()
            .find(|s| s.recipient_user_id == d.recipient_user_id)
        {
            return Ok(kept.clone());
        }
        let kept = self.earlier.clone().unwrap_or_else(|| d.clone());
        stored.push(kept.clone());
        Ok(kept)
    }
}

struct FakeApprovals(Mutex<Option<Approval>>);

#[async_trait::async_trait]
impl ApprovalSource for FakeApprovals {
    async fn get_approval(&self, _: &str, _: &str) -> Result<Option<Approval>, String> {
        Ok(self.0.lock().unwrap().clone())
    }
}

#[derive(Default)]
struct FakeSlack {
    posts: Mutex<Vec<(String, String, String)>>,
    updates: Mutex<Vec<(String, String, String)>>,
    deletes: Mutex<Vec<(String, String)>>,
    post_error: Option<String>,
    update_error: Option<String>,
}

#[async_trait::async_trait]
impl SlackMessenger for FakeSlack {
    async fn post(
        &self,
        token: &str,
        user: &str,
        m: &DmMessage,
    ) -> Result<(String, String), String> {
        assert_eq!(token, "xoxb-acme");
        if let Some(e) = &self.post_error {
            return Err(e.clone());
        }
        let mut posts = self.posts.lock().unwrap();
        posts.push((user.into(), m.text.clone(), String::new()));
        Ok((
            format!("D-{user}"),
            format!("1700000000.00000{}", posts.len()),
        ))
    }
    async fn update(
        &self,
        token: &str,
        channel: &str,
        ts: &str,
        m: &DmMessage,
    ) -> Result<(), String> {
        assert_eq!(token, "xoxb-acme");
        if let Some(e) = &self.update_error {
            return Err(e.clone());
        }
        self.updates
            .lock()
            .unwrap()
            .push((channel.into(), ts.into(), m.text.clone()));
        Ok(())
    }
    async fn delete(&self, token: &str, channel: &str, ts: &str) -> Result<(), String> {
        assert_eq!(token, "xoxb-acme");
        self.deletes
            .lock()
            .unwrap()
            .push((channel.into(), ts.into()));
        Ok(())
    }
}

async fn store_with_link(linked: bool) -> InMemoryIntegrationStore {
    let store = InMemoryIntegrationStore::new();
    let i = store
        .create_integration(&CreateIntegrationInput {
            organisation: "acme".into(),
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
        .upsert_slack_baseline(&SlackBaseline::legacy(&i.id, &[]))
        .await
        .unwrap();
    if linked {
        store
            .upsert_slack_user_link(&SlackUserLink {
                id: "l1".into(),
                user_id: KASPER.into(),
                team_id: "T1".into(),
                team_name: "Acme".into(),
                slack_user_id: "UKASPER".into(),
                slack_username: "kasper".into(),
                created_at: String::new(),
            })
            .await
            .unwrap();
    }
    store
}

fn forest() -> FakeForest {
    let mut f = FakeForest::default();
    f.members.insert(
        KASPER.into(),
        RecipientProfile {
            user_id: KASPER.into(),
            username: "kjuulh".into(),
            emails: vec![UserEmail {
                email: "kasper@acme.io".into(),
                verified: true,
            }],
            github_user_ids: vec![],
        },
    );
    f
}

fn approval(status: &str) -> Approval {
    Approval {
        id: ID.into(),
        organisation: "acme".into(),
        project: "web".into(),
        kind: "plan".into(),
        release_intent_id: "0193a9f0-0000-7000-8000-000000000000".into(),
        stage_id: "plan-prod".into(),
        environment: "prod".into(),
        release_slug: "calm-otter".into(),
        status: status.into(),
        close_reason: String::new(),
        resolved_by: String::new(),
        requested_at: chrono::Utc::now().to_rfc3339(),
        author_user_id: KASPER.into(),
        author_attribution: "actor".into(),
    }
}

struct World {
    store: InMemoryIntegrationStore,
    forest: FakeForest,
    deliveries: FakeDeliveries,
    slack: FakeSlack,
    approvals: FakeApprovals,
}

impl World {
    async fn new() -> Self {
        Self {
            store: store_with_link(true).await,
            forest: forest(),
            deliveries: FakeDeliveries::default(),
            slack: FakeSlack::default(),
            approvals: FakeApprovals(Mutex::new(Some(approval("open")))),
        }
    }

    fn dms(&self) -> ApprovalDms<'_> {
        ApprovalDms {
            store: &self.store,
            recipients: Some(&self.forest),
            directory: None,
            deliveries: &self.deliveries,
            approvals: &self.approvals,
            slack: &self.slack,
            forage_url: "https://forest.example",
        }
    }
}

#[tokio::test]
async fn a_request_dms_the_linked_author_once_and_records_it() {
    let w = World::new().await;
    w.dms().requested(&approval("open")).await.unwrap();
    w.dms().requested(&approval("open")).await.unwrap();

    let posts = w.slack.posts.lock().unwrap().clone();
    assert_eq!(posts.len(), 1, "{posts:?}");
    assert_eq!(posts[0].0, "UKASPER");
    assert!(posts[0].1.contains("Approval needed"), "{}", posts[0].1);
    assert_eq!(
        w.deliveries.stored.lock().unwrap().as_slice(),
        [Delivery {
            recipient_user_id: KASPER.into(),
            slack_team_id: "T1".into(),
            slack_channel: "D-UKASPER".into(),
            slack_ts: "1700000000.000001".into(),
        }]
    );
}

#[tokio::test]
async fn an_author_without_a_slack_identity_is_not_dmed() {
    let mut w = World::new().await;
    w.store = store_with_link(false).await;
    w.dms().requested(&approval("open")).await.unwrap();
    assert!(w.slack.posts.lock().unwrap().is_empty());
    assert!(w.deliveries.stored.lock().unwrap().is_empty());
}

#[tokio::test]
async fn an_author_who_left_the_organisation_is_not_dmed() {
    let mut w = World::new().await;
    w.forest = FakeForest::default();
    w.dms().requested(&approval("open")).await.unwrap();
    assert!(w.slack.posts.lock().unwrap().is_empty());
}

#[tokio::test]
async fn losing_the_race_to_record_deletes_our_own_dm() {
    let mut w = World::new().await;
    w.deliveries.earlier = Some(Delivery {
        recipient_user_id: KASPER.into(),
        slack_team_id: "T1".into(),
        slack_channel: "D-UKASPER".into(),
        slack_ts: "1699999999.000001".into(),
    });
    w.dms().requested(&approval("open")).await.unwrap();
    assert_eq!(
        w.slack.deletes.lock().unwrap().as_slice(),
        [("D-UKASPER".to_string(), "1700000000.000001".to_string())]
    );
}

#[tokio::test]
async fn a_dm_forest_would_not_record_is_taken_back_and_retried() {
    let mut w = World::new().await;
    w.deliveries.record_failures = Mutex::new(5);
    assert!(w.dms().requested(&approval("open")).await.is_err());
    assert_eq!(w.slack.deletes.lock().unwrap().len(), 1);
}

#[tokio::test]
async fn one_failed_record_is_retried_before_anything_is_deleted() {
    let mut w = World::new().await;
    w.deliveries.record_failures = Mutex::new(1);
    w.dms().requested(&approval("open")).await.unwrap();
    assert!(w.slack.deletes.lock().unwrap().is_empty());
    assert_eq!(w.deliveries.stored.lock().unwrap().len(), 1);
}

#[tokio::test]
async fn a_record_whose_response_was_lost_keeps_the_dm() {
    let mut w = World::new().await;
    w.deliveries.record_failures = Mutex::new(5);
    w.deliveries.lose_responses = true;
    assert!(w.dms().requested(&approval("open")).await.is_ok());
    assert!(w.slack.deletes.lock().unwrap().is_empty());
    assert_eq!(w.slack.posts.lock().unwrap().len(), 1);
}

#[tokio::test]
async fn forest_being_down_during_routing_is_retried_without_a_dm() {
    let mut w = World::new().await;
    w.forest.down = true;
    assert!(w.dms().requested(&approval("open")).await.is_err());
    assert!(w.slack.posts.lock().unwrap().is_empty());
}

#[tokio::test]
async fn an_approval_resolved_while_its_dm_was_sent_is_edited_at_once() {
    let w = World::new().await;
    let mut approved = approval("approved");
    approved.resolved_by = "kjuulh".into();
    *w.approvals.0.lock().unwrap() = Some(approved);
    w.dms().requested(&approval("open")).await.unwrap();
    let updates = w.slack.updates.lock().unwrap().clone();
    assert_eq!(updates.len(), 1, "{updates:?}");
    assert!(updates[0].2.contains("Approved by kjuulh"));
}

#[tokio::test]
async fn an_author_id_in_another_case_is_still_one_recipient() {
    let w = World::new().await;
    let mut a = approval("open");
    a.author_user_id = KASPER.to_ascii_uppercase();
    w.dms().requested(&a).await.unwrap();
    w.dms().requested(&a).await.unwrap();
    assert_eq!(w.slack.posts.lock().unwrap().len(), 1);
    assert!(w.slack.deletes.lock().unwrap().is_empty());
    assert_eq!(
        w.deliveries.stored.lock().unwrap()[0].recipient_user_id,
        KASPER
    );
}

#[tokio::test]
async fn a_retryable_edit_error_is_retried() {
    let mut w = World::new().await;
    w.dms().requested(&approval("open")).await.unwrap();
    w.slack.update_error = Some("slack chat.update: ratelimited".into());
    assert!(w.dms().resolved(&approval("closed")).await.is_err());
}

#[test]
fn a_local_forage_url_gets_no_link() {
    let m = render(&approval("open"), "http://localhost:3000");
    let blocks = serde_json::to_string(&m.blocks).unwrap();
    assert!(!blocks.contains("localhost"), "{blocks}");
}

#[tokio::test]
async fn forest_being_down_before_sending_is_retried_without_a_dm() {
    let mut w = World::new().await;
    w.deliveries.down = true;
    assert!(w.dms().requested(&approval("open")).await.is_err());
    assert!(w.slack.posts.lock().unwrap().is_empty());
}

#[tokio::test]
async fn slack_errors_retry_only_when_a_retry_can_help() {
    let mut w = World::new().await;
    w.slack.post_error = Some("slack chat.postMessage: ratelimited".into());
    assert!(w.dms().requested(&approval("open")).await.is_err());
    w.slack.post_error = Some("slack chat.postMessage: channel_not_found".into());
    assert!(w.dms().requested(&approval("open")).await.is_ok());
    assert!(w.deliveries.stored.lock().unwrap().is_empty());
}

#[tokio::test]
async fn a_resolution_edits_every_recorded_dm_in_place() {
    let w = World::new().await;
    w.dms().requested(&approval("open")).await.unwrap();
    let mut approved = approval("approved");
    approved.resolved_by = "kjuulh".into();
    w.dms().resolved(&approved).await.unwrap();

    let updates = w.slack.updates.lock().unwrap().clone();
    assert_eq!(updates.len(), 1);
    assert_eq!(
        (updates[0].0.as_str(), updates[0].1.as_str()),
        ("D-UKASPER", "1700000000.000001")
    );
    assert!(
        updates[0].2.contains("Approved by kjuulh"),
        "{}",
        updates[0].2
    );
}

#[tokio::test]
async fn a_resolution_with_no_recorded_dm_sends_nothing() {
    let w = World::new().await;
    w.dms().resolved(&approval("closed")).await.unwrap();
    assert!(w.slack.posts.lock().unwrap().is_empty());
    assert!(w.slack.updates.lock().unwrap().is_empty());
}

#[tokio::test]
async fn a_dm_deleted_in_slack_is_not_retried() {
    let mut w = World::new().await;
    w.dms().requested(&approval("open")).await.unwrap();
    w.slack.update_error = Some("slack chat.update: message_not_found".into());
    assert!(w.dms().resolved(&approval("closed")).await.is_ok());
    w.slack.update_error = Some("slack chat.update http: connection reset".into());
    assert!(w.dms().resolved(&approval("closed")).await.is_err());
}

#[test]
fn the_message_says_what_waits_and_links_the_release() {
    let m = render(&approval("open"), "https://forest.example/");
    assert!(m.text.starts_with("Approval needed"), "{}", m.text);
    let blocks = serde_json::to_string(&m.blocks).unwrap();
    assert!(
        blocks.contains("https://forest.example/orgs/acme/projects/web/releases/calm-otter"),
        "{blocks}"
    );
    assert!(blocks.contains("prod"), "{blocks}");
}

#[test]
fn each_outcome_reads_plainly() {
    let mut a = approval("approved");
    a.resolved_by = "kjuulh".into();
    assert!(render(&a, "").text.starts_with("Approved by kjuulh"));
    a.status = "rejected".into();
    assert!(render(&a, "").text.starts_with("Rejected by kjuulh"));
    a.status = "closed".into();
    for (reason, says) in [
        ("superseded", "Superseded"),
        ("stale", "Stale"),
        ("cancelled", "Cancelled"),
        ("finished", "Release ended"),
        ("waived", "No longer needs approval"),
    ] {
        a.close_reason = reason.into();
        assert!(
            render(&a, "").text.starts_with(says),
            "{reason}: {}",
            render(&a, "").text
        );
    }
}

#[test]
fn names_from_forest_cannot_inject_slack_markup() {
    let mut a = approval("approved");
    a.resolved_by = "<!channel>".into();
    a.project = "web<>&".into();
    let m = render(&a, "");
    let all = format!("{} {}", m.text, serde_json::to_string(&m.blocks).unwrap());
    assert!(!all.contains("<!channel>"), "{all}");
}

fn theirs() -> Delivery {
    Delivery {
        recipient_user_id: KASPER.into(),
        slack_team_id: "T1".into(),
        slack_channel: "D-UKASPER".into(),
        slack_ts: "1699999999.000001".into(),
    }
}

#[tokio::test]
async fn a_read_back_that_finds_another_replicas_dm_deletes_ours() {
    let mut w = World::new().await;
    w.deliveries.record_failures = Mutex::new(5);
    w.deliveries.lose_responses = true;
    w.deliveries.earlier = Some(theirs());
    assert!(w.dms().requested(&approval("open")).await.is_ok());
    assert_eq!(
        w.slack.deletes.lock().unwrap().as_slice(),
        [("D-UKASPER".to_string(), "1700000000.000001".to_string())]
    );
}

#[tokio::test]
async fn a_read_back_that_fails_takes_the_dm_back_and_retries() {
    let mut w = World::new().await;
    w.deliveries.record_failures = Mutex::new(5);
    w.deliveries.fail_list_from = Some(2);
    assert!(w.dms().requested(&approval("open")).await.is_err());
    assert_eq!(w.slack.deletes.lock().unwrap().len(), 1);
}

struct BrokenDirectory;

#[async_trait::async_trait]
impl crate::integrations::direct::SlackDirectory for BrokenDirectory {
    async fn lookup_by_email(
        &self,
        _: &str,
        _: &str,
    ) -> Result<Option<crate::integrations::baseline::SlackDirectoryUser>, String> {
        Err("slack users.lookupByEmail: invalid_auth".into())
    }
}

#[tokio::test]
async fn a_slack_directory_error_is_not_retried() {
    let mut w = World::new().await;
    w.store = store_with_link(false).await;
    let teams = crate::integrations::direct::slack_teams(&w.store, "acme").await;
    let mut b = SlackBaseline::legacy(&teams[0].integration.id, &[]);
    b.directory_mapping = true;
    w.store.upsert_slack_baseline(&b).await.unwrap();
    let dms = ApprovalDms {
        directory: Some(&BrokenDirectory),
        ..w.dms()
    };
    assert!(dms.requested(&approval("open")).await.is_ok());
    assert!(w.slack.posts.lock().unwrap().is_empty());
}
