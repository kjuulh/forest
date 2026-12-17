use mire::{Aggregate, Command};
use uuid::Uuid;

use super::*;

fn record(ts: &str) -> RecordNotification {
    RecordNotification {
        organisation: "understory".into(),
        approval_id: format!("{}/plan/plan-prod", Uuid::nil()),
        recipient_user_id: Uuid::nil(),
        slack_team_id: "T1".into(),
        slack_channel: "D1".into(),
        slack_ts: ts.into(),
        at: chrono::DateTime::UNIX_EPOCH,
    }
}

#[test]
fn a_delivery_is_recorded_once_and_the_first_one_wins() {
    let mut state = ApprovalNotification::default();
    let events = record("1.1")
        .handle(&state)
        .unwrap_or_else(|never| match never {});
    assert_eq!(events.len(), 1);
    for e in &events {
        state.apply(e);
    }
    assert!(
        record("2.2")
            .handle(&state)
            .unwrap_or_else(|never| match never {})
            .is_empty()
    );
}

#[test]
fn the_stream_id_ends_in_the_recipient() {
    let recipient = Uuid::from_u128(1);
    let id = stream_id("a/plan/b/c", recipient);
    assert_eq!(
        id.rsplit_once('/'),
        Some(("a/plan/b/c", recipient.to_string().as_str()))
    );
}
