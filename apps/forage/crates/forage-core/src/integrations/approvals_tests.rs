use std::collections::{HashMap, HashSet};
use std::sync::Mutex;

use chrono::{Duration, Utc};

use super::*;

#[derive(Default)]
struct FakeApprovals {
    approvals: HashMap<String, Approval>,
    unavailable: bool,
    reads: Mutex<Vec<(String, String)>>,
}

#[async_trait::async_trait]
impl ApprovalSource for FakeApprovals {
    async fn get_approval(&self, organisation: &str, id: &str) -> Result<Option<Approval>, String> {
        self.reads
            .lock()
            .unwrap()
            .push((organisation.to_string(), id.to_string()));
        if self.unavailable {
            return Err("forest is down".into());
        }
        Ok(self
            .approvals
            .get(id)
            .filter(|a| a.organisation == organisation)
            .cloned())
    }
}

const ORG: &str = "understory";
const ID: &str = "0193a9f0-0000-7000-8000-000000000000/plan/plan-prod";

fn approval(status: &str, requested_ago: Duration) -> Approval {
    Approval {
        id: ID.into(),
        organisation: ORG.into(),
        project: "agent-gateway".into(),
        kind: "plan".into(),
        release_intent_id: "0193a9f0-0000-7000-8000-000000000000".into(),
        stage_id: "plan-prod".into(),
        environment: "prod".into(),
        release_slug: "calm-otter".into(),
        status: status.into(),
        close_reason: String::new(),
        resolved_by: String::new(),
        requested_at: (Utc::now() - requested_ago).to_rfc3339(),
        author_user_id: AUTHOR.into(),
        author_attribution: "actor".into(),
    }
}

fn source(a: Approval) -> FakeApprovals {
    FakeApprovals {
        approvals: HashMap::from([(a.id.clone(), a)]),
        ..Default::default()
    }
}

const AUTHOR: &str = "0193a9f0-0000-7000-8000-00000000aaaa";

fn allowed() -> HashSet<String> {
    HashSet::from([AUTHOR.to_string()])
}

async fn run(source: &FakeApprovals, resource_type: &str, action: &str) -> Result<Triage, String> {
    triage(
        source,
        &allowed(),
        ORG,
        resource_type,
        action,
        ID,
        Utc::now(),
    )
    .await
}

#[tokio::test]
async fn a_fresh_open_request_goes_on() {
    let a = approval("open", Duration::minutes(5));
    let got = run(&source(a.clone()), APPROVAL_RESOURCE_TYPE, "requested").await;
    assert_eq!(got, Ok(Triage::Requested(a)));
}

#[tokio::test]
async fn a_request_older_than_a_day_is_skipped() {
    let a = approval("open", Duration::hours(25));
    let got = run(&source(a), APPROVAL_RESOURCE_TYPE, "requested").await;
    assert_eq!(got, Ok(Triage::Skipped(Skip::Stale)));
}

#[tokio::test]
async fn a_request_no_longer_open_is_skipped() {
    let a = approval("approved", Duration::minutes(5));
    let got = run(&source(a), APPROVAL_RESOURCE_TYPE, "requested").await;
    assert_eq!(got, Ok(Triage::Skipped(Skip::NoLongerOpen)));
}

#[tokio::test]
async fn a_request_whose_approval_is_gone_is_skipped() {
    let got = run(
        &FakeApprovals::default(),
        APPROVAL_RESOURCE_TYPE,
        "requested",
    )
    .await;
    assert_eq!(got, Ok(Triage::Skipped(Skip::Gone)));
}

#[tokio::test]
async fn an_unreadable_request_time_is_skipped() {
    let mut a = approval("open", Duration::minutes(5));
    a.requested_at = "yesterday".into();
    let got = run(&source(a), APPROVAL_RESOURCE_TYPE, "requested").await;
    assert_eq!(got, Ok(Triage::Skipped(Skip::Stale)));
}

#[tokio::test]
async fn a_resolution_goes_on_whatever_its_age() {
    for action in ["approved", "rejected", "closed"] {
        let a = approval("closed", Duration::days(3));
        let got = run(&source(a.clone()), APPROVAL_RESOURCE_TYPE, action).await;
        assert_eq!(got, Ok(Triage::Resolved(a)), "{action}");
    }
}

#[tokio::test]
async fn other_events_are_ignored_without_reading_forest() {
    let s = source(approval("open", Duration::minutes(5)));
    assert_eq!(
        run(&s, "integration_event", "requested").await,
        Ok(Triage::Skipped(Skip::NotAnApproval))
    );
    assert_eq!(
        run(&s, APPROVAL_RESOURCE_TYPE, "renamed").await,
        Ok(Triage::Skipped(Skip::NotAnApproval))
    );
    assert!(s.reads.lock().unwrap().is_empty());
}

#[tokio::test]
async fn forest_being_unavailable_is_an_error_to_retry() {
    let s = FakeApprovals {
        unavailable: true,
        ..Default::default()
    };
    assert!(run(&s, APPROVAL_RESOURCE_TYPE, "requested").await.is_err());
    assert!(run(&s, APPROVAL_RESOURCE_TYPE, "closed").await.is_err());
}

#[tokio::test]
async fn an_approval_is_only_read_in_the_subscriptions_organisation() {
    let s = source(approval("open", Duration::minutes(5)));
    let got = triage(
        &s,
        &allowed(),
        "someone-else",
        APPROVAL_RESOURCE_TYPE,
        "requested",
        ID,
        Utc::now(),
    )
    .await;
    assert_eq!(got, Ok(Triage::Skipped(Skip::Gone)));
    assert_eq!(
        s.reads.lock().unwrap().as_slice(),
        [("someone-else".to_string(), ID.to_string())]
    );
}

#[tokio::test]
async fn the_author_matches_the_allow_list_whatever_its_case() {
    let mut a = approval("open", Duration::minutes(5));
    a.author_user_id = AUTHOR.to_ascii_uppercase();
    let got = run(&source(a.clone()), APPROVAL_RESOURCE_TYPE, "requested").await;
    assert_eq!(got, Ok(Triage::Requested(a)));
}

#[tokio::test]
async fn only_an_allowed_author_is_told() {
    for author in ["0193a9f0-0000-7000-8000-00000000bbbb", ""] {
        let mut a = approval("open", Duration::minutes(5));
        a.author_user_id = author.into();
        let got = run(&source(a), APPROVAL_RESOURCE_TYPE, "requested").await;
        assert_eq!(got, Ok(Triage::Skipped(Skip::NotAllowed)), "{author:?}");
    }
    let got = triage(
        &source(approval("open", Duration::minutes(5))),
        &HashSet::new(),
        ORG,
        APPROVAL_RESOURCE_TYPE,
        "requested",
        ID,
        Utc::now(),
    )
    .await;
    assert_eq!(got, Ok(Triage::Skipped(Skip::NotAllowed)));
}

#[tokio::test]
async fn a_request_is_fresh_up_to_exactly_a_day() {
    let now = Utc::now();
    let mut a = approval("open", Duration::zero());
    a.requested_at = (now - Duration::seconds(MAX_DM_EVENT_AGE_SECS)).to_rfc3339();
    let s = source(a.clone());
    let allowed = allowed();
    let at = |t| {
        triage(
            &s,
            &allowed,
            ORG,
            APPROVAL_RESOURCE_TYPE,
            "requested",
            ID,
            t,
        )
    };
    assert_eq!(at(now).await, Ok(Triage::Requested(a)));
    assert_eq!(
        at(now + Duration::seconds(1)).await,
        Ok(Triage::Skipped(Skip::Stale))
    );
}

#[tokio::test]
async fn a_resolution_whose_approval_is_gone_is_skipped() {
    let got = run(&FakeApprovals::default(), APPROVAL_RESOURCE_TYPE, "closed").await;
    assert_eq!(got, Ok(Triage::Skipped(Skip::Gone)));
}
