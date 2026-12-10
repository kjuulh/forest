use chrono::Utc;
use mire::{Aggregate, Command};
use uuid::Uuid;

use super::*;

fn request() -> ApprovalCommand {
    ApprovalCommand::Request {
        request: ApprovalRequest {
            kind: ApprovalKind::Plan,
            organisation: "understory".into(),
            project: "infra".into(),
            intent_id: Uuid::now_v7(),
            stage_id: "plan-prod".into(),
            environment: "prod".into(),
            release_slug: Some("calm-otter".into()),
            approvers: vec![],
        },
        at: Utc::now(),
    }
}

fn run(state: &mut Approval, command: ApprovalCommand) -> Vec<ApprovalEvent> {
    let events = command.handle(state).unwrap_or_else(|never| match never {});
    for e in &events {
        state.apply(e);
    }
    events
}

#[test]
fn a_request_is_recorded_once() {
    let mut state = Approval::default();
    assert_eq!(run(&mut state, request()).len(), 1);
    assert_eq!(state.state, ApprovalState::Open);
    assert!(run(&mut state, request()).is_empty());
}

#[test]
fn an_open_approval_resolves_once() {
    let mut state = Approval::default();
    run(&mut state, request());
    let approved = run(
        &mut state,
        ApprovalCommand::Approve {
            by: Some(Decider {
                username: "kjuulh".into(),
                user_id: None,
            }),
            at: Utc::now(),
        },
    );
    assert!(
        matches!(approved.as_slice(), [ApprovalEvent::Approved { by: Some(b), .. }] if b == "kjuulh")
    );
    assert_eq!(state.state, ApprovalState::Approved);

    let closed = run(
        &mut state,
        ApprovalCommand::Close {
            reason: CloseReason::Finished,
            at: Utc::now(),
        },
    );
    assert!(closed.is_empty());
    assert_eq!(state.state, ApprovalState::Approved);
}

#[test]
fn an_outcome_without_a_request_records_nothing() {
    let mut state = Approval::default();
    for command in [
        ApprovalCommand::Approve {
            by: None,
            at: Utc::now(),
        },
        ApprovalCommand::Reject {
            by: None,
            at: Utc::now(),
        },
        ApprovalCommand::Close {
            reason: CloseReason::Superseded,
            at: Utc::now(),
        },
    ] {
        assert!(run(&mut state, command).is_empty());
    }
    assert_eq!(state.state, ApprovalState::NonExistent);
}

#[test]
fn a_resolved_approval_is_not_requested_again() {
    let mut state = Approval::default();
    run(&mut state, request());
    run(
        &mut state,
        ApprovalCommand::Close {
            reason: CloseReason::Stale,
            at: Utc::now(),
        },
    );
    assert!(run(&mut state, request()).is_empty());
    assert_eq!(state.state, ApprovalState::Closed);
}

#[test]
fn a_request_recorded_before_kinds_existed_is_a_plan_approval() {
    let event: ApprovalEvent = serde_json::from_value(serde_json::json!({
        "type": "requested",
        "organisation": "understory",
        "project": "infra",
        "intent_id": Uuid::now_v7(),
        "stage_id": "plan-prod",
        "environment": "prod",
        "requested_at": Utc::now(),
    }))
    .expect("decode");
    assert!(matches!(
        event,
        ApprovalEvent::Requested {
            kind: ApprovalKind::Plan,
            ..
        }
    ));
}
