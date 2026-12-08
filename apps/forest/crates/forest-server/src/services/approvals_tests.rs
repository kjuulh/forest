use super::*;

fn stage(status: StageStatus, approval: Option<ApprovalStatus>) -> StageState {
    StageState {
        status,
        approval_status: approval,
        ..StageState::pending()
    }
}

#[test]
fn a_parked_stage_of_an_active_intent_wants_a_request() {
    let s = stage(StageStatus::Active, Some(ApprovalStatus::AwaitingApproval));
    assert_eq!(wanted(Some(&s), true, None), Wanted::Request);
}

#[test]
fn the_acting_user_is_who_approved() {
    let mut s = stage(StageStatus::Active, Some(ApprovalStatus::Approved));
    s.approved_by = Some("earlier".into());
    let kjuulh = Decider {
        username: "kjuulh".into(),
        user_id: Some(uuid::Uuid::now_v7()),
    };
    assert_eq!(
        wanted(Some(&s), true, Some(&kjuulh)),
        Wanted::Approve(Some(kjuulh.clone()))
    );
    assert_eq!(
        wanted(Some(&s), true, None),
        Wanted::Approve(Some(Decider {
            username: "earlier".into(),
            user_id: None,
        }))
    );
}

#[test]
fn a_stale_plan_closes_as_stale() {
    let mut s = stage(StageStatus::Active, Some(ApprovalStatus::AwaitingApproval));
    s.stale_by = Some("newer".into());
    assert_eq!(
        wanted(Some(&s), true, None),
        Wanted::Close(CloseReason::Stale)
    );
}

#[test]
fn a_superseded_plan_closes_as_superseded() {
    let s = stage(StageStatus::Superseded, None);
    assert_eq!(
        wanted(Some(&s), true, None),
        Wanted::Close(CloseReason::Superseded)
    );
}

#[test]
fn a_wait_that_ends_without_a_decision_is_cancelled_or_finished() {
    let s = stage(
        StageStatus::Cancelled,
        Some(ApprovalStatus::AwaitingApproval),
    );
    assert_eq!(
        wanted(Some(&s), true, None),
        Wanted::Close(CloseReason::Cancelled)
    );
    let s = stage(StageStatus::Active, Some(ApprovalStatus::AwaitingApproval));
    assert_eq!(
        wanted(Some(&s), false, None),
        Wanted::Close(CloseReason::Finished)
    );
}

#[test]
fn a_held_back_deploy_is_requested_once() {
    let s = stage(StageStatus::Pending, None);
    assert_eq!(
        policy_step(Some(&s), true, false, true),
        Some(PolicyStep::Request)
    );
    assert_eq!(policy_step(Some(&s), true, true, true), None);
    assert_eq!(policy_step(Some(&s), false, true, true), None);
    assert_eq!(policy_step(Some(&s), false, false, true), None);
}

#[test]
fn a_waiting_deploy_resolves_by_how_its_stage_moved() {
    let cases = [
        (StageStatus::Active, true, Some(PolicyStep::Proceeded)),
        (StageStatus::Succeeded, true, Some(PolicyStep::Proceeded)),
        (
            StageStatus::Superseded,
            true,
            Some(PolicyStep::Close(CloseReason::Superseded)),
        ),
        (
            StageStatus::Failed,
            true,
            Some(PolicyStep::Close(CloseReason::Cancelled)),
        ),
        (
            StageStatus::Pending,
            false,
            Some(PolicyStep::Close(CloseReason::Finished)),
        ),
    ];
    for (status, intent_active, expected) in cases {
        let s = stage(status, None);
        assert_eq!(
            policy_step(Some(&s), false, true, intent_active),
            expected,
            "{status:?}"
        );
    }
}
