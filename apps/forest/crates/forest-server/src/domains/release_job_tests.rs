use mire::{Aggregate, Command};

use super::*;

fn at() -> DateTime<Utc> {
    "2026-12-03T12:00:00Z".parse().unwrap()
}

fn offer() -> ReleaseJobCommand {
    ReleaseJobCommand::Offer {
        organisation: "acme".into(),
        release_state_id: Uuid::nil(),
        attempt: 1,
        destination_id: Uuid::nil(),
        kind: JobKind::Apply,
        at: at(),
    }
}

fn claim(owner: &str, fence: i64) -> ReleaseJobCommand {
    ReleaseJobCommand::Claim {
        owner: owner.into(),
        fence,
        at: at(),
    }
}

fn complete(fence: i64, outcome: Outcome) -> ReleaseJobCommand {
    ReleaseJobCommand::Complete {
        fence,
        outcome,
        error: (outcome == Outcome::Failed).then(|| "boom".into()),
        at: at(),
    }
}

fn expire(fence: i64) -> ReleaseJobCommand {
    ReleaseJobCommand::Expire {
        fence,
        reason: InterruptReason::LeaseExpired,
        at: at(),
    }
}

fn run(job: &mut ReleaseJob, command: ReleaseJobCommand) -> Result<usize, ReleaseJobError> {
    let events = command.handle(job)?;
    for event in &events {
        job.apply(event);
    }
    Ok(events.len())
}

fn claimed(owner: &str) -> ReleaseJob {
    let mut job = ReleaseJob::default();
    run(&mut job, offer()).unwrap();
    run(&mut job, claim(owner, 2)).unwrap();
    job
}

#[test]
fn an_offered_job_is_claimed_with_the_fence_given() {
    let job = claimed("embedded:r1");
    assert_eq!(job.status, JobStatus::Claimed);
    assert_eq!(job.owner.as_deref(), Some("embedded:r1"));
    assert_eq!(job.fence, Some(2));
}

#[test]
fn offering_twice_records_nothing_the_second_time() {
    let mut job = ReleaseJob::default();
    assert_eq!(run(&mut job, offer()), Ok(1));
    assert_eq!(run(&mut job, offer()), Ok(0));
}

#[test]
fn a_job_never_offered_cannot_be_claimed() {
    let mut job = ReleaseJob::default();
    assert_eq!(
        run(&mut job, claim("embedded:r1", 1)),
        Err(ReleaseJobError::NotOffered)
    );
}

#[test]
fn a_second_claim_by_another_owner_is_refused() {
    let mut job = claimed("embedded:r1");
    assert_eq!(
        run(&mut job, claim("embedded:r2", 3)),
        Err(ReleaseJobError::AlreadyClaimed("embedded:r1".into()))
    );
}

#[test]
fn repeating_the_same_claim_records_nothing() {
    let mut job = claimed("embedded:r1");
    assert_eq!(run(&mut job, claim("embedded:r1", 2)), Ok(0));
}

#[test]
fn completing_with_a_stale_fence_is_refused() {
    let mut job = claimed("embedded:r1");
    assert_eq!(
        run(&mut job, complete(1, Outcome::Succeeded)),
        Err(ReleaseJobError::StaleFence { presented: 1 })
    );
    assert_eq!(job.status, JobStatus::Claimed);
}

#[test]
fn completing_with_the_current_fence_ends_the_job_once() {
    let mut job = claimed("embedded:r1");
    assert_eq!(run(&mut job, complete(2, Outcome::Failed)), Ok(1));
    assert_eq!(job.status, JobStatus::Failed);
    assert_eq!(run(&mut job, complete(2, Outcome::Failed)), Ok(0));
    assert_eq!(
        run(&mut job, complete(2, Outcome::Succeeded)),
        Err(ReleaseJobError::Ended)
    );
}

#[test]
fn expiring_after_completion_records_nothing() {
    let mut job = claimed("embedded:r1");
    run(&mut job, complete(2, Outcome::Succeeded)).unwrap();
    assert_eq!(run(&mut job, expire(2)), Ok(0));
    assert_eq!(job.status, JobStatus::Succeeded);
}

#[test]
fn an_expired_job_cannot_be_completed() {
    let mut job = claimed("embedded:r1");
    assert_eq!(run(&mut job, expire(2)), Ok(1));
    assert_eq!(job.status, JobStatus::Interrupted);
    assert_eq!(
        run(&mut job, complete(2, Outcome::Succeeded)),
        Err(ReleaseJobError::Ended)
    );
}

#[test]
fn expiring_an_unclaimed_job_is_refused() {
    let mut job = ReleaseJob::default();
    run(&mut job, offer()).unwrap();
    assert_eq!(run(&mut job, expire(2)), Err(ReleaseJobError::NotClaimed));
}

#[test]
fn apply_start_is_recorded_once_and_only_by_the_holder() {
    let mut job = claimed("embedded:r1");
    let start = |fence| ReleaseJobCommand::StartApply { fence, at: at() };
    assert_eq!(
        run(&mut job, start(1)),
        Err(ReleaseJobError::StaleFence { presented: 1 })
    );
    assert_eq!(run(&mut job, start(2)), Ok(1));
    assert!(job.apply_started);
    assert_eq!(run(&mut job, start(2)), Ok(0));
}

#[test]
fn a_released_job_can_be_claimed_again() {
    let mut job = claimed("embedded:r1");
    let release = ReleaseJobCommand::Release {
        fence: 2,
        reason: "draining".into(),
        at: at(),
    };
    assert_eq!(run(&mut job, release), Ok(1));
    assert_eq!(job.status, JobStatus::Offered);
    assert_eq!(run(&mut job, claim("embedded:r2", 4)), Ok(1));
    assert_eq!(job.fence, Some(4));
}

fn withdraw() -> ReleaseJobCommand {
    ReleaseJobCommand::Withdraw {
        release_status: "CANCELLED".into(),
        at: at(),
    }
}

#[test]
fn an_offered_job_is_withdrawn_once_and_then_cannot_be_claimed() {
    let mut job = ReleaseJob::default();
    run(&mut job, offer()).unwrap();
    assert_eq!(run(&mut job, withdraw()), Ok(1));
    assert_eq!(job.status, JobStatus::Withdrawn);
    assert!(job.status.is_terminal());
    assert_eq!(run(&mut job, withdraw()), Ok(0));
    assert_eq!(
        run(&mut job, claim("embedded:r1", 3)),
        Err(ReleaseJobError::Ended)
    );
    assert_eq!(
        run(&mut job, offer()),
        Ok(0),
        "a withdrawn job is not offered again"
    );
    assert_eq!(run(&mut job, expire(3)), Ok(0));
}

#[test]
fn withdrawing_a_claimed_or_ended_job_records_nothing() {
    let mut job = claimed("embedded:r1");
    assert_eq!(run(&mut job, withdraw()), Ok(0));
    assert_eq!(job.status, JobStatus::Claimed);
    run(&mut job, complete(2, Outcome::Succeeded)).unwrap();
    assert_eq!(run(&mut job, withdraw()), Ok(0));
    assert_eq!(job.status, JobStatus::Succeeded);
    assert_eq!(run(&mut ReleaseJob::default(), withdraw()), Ok(0));
}

#[test]
fn a_withdrawn_event_round_trips() {
    let event = ReleaseJobEvent::Withdrawn {
        release_status: "FAILED".into(),
        at: at(),
    };
    let json = serde_json::to_value(&event).unwrap();
    assert_eq!(json["type"], "withdrawn");
    assert_eq!(
        serde_json::from_value::<ReleaseJobEvent>(json).unwrap(),
        event
    );
}

#[test]
fn a_job_id_round_trips_and_rejects_anything_else() {
    let id = Uuid::now_v7();
    assert_eq!(parse_job_id(&job_id(id, 3)), Some((id, 3)));
    assert_eq!(parse_job_id("not-a-job"), None);
    assert_eq!(parse_job_id(&format!("{id}/x")), None);
}

fn interrupt(fence: i64, tofu_exit: TofuExit) -> ReleaseJobCommand {
    ReleaseJobCommand::Interrupt {
        fence,
        reason: InterruptReason::Drained,
        tofu_exit,
        at: at(),
    }
}

#[test]
fn a_holder_interrupt_records_how_terraform_exited_once() {
    let mut job = claimed("embedded:r1");
    assert_eq!(
        run(&mut job, interrupt(1, TofuExit::Graceful)),
        Err(ReleaseJobError::StaleFence { presented: 1 })
    );
    let events = interrupt(2, TofuExit::Killed).handle(&job).unwrap();
    assert!(matches!(
        events.as_slice(),
        [ReleaseJobEvent::Interrupted {
            reason: InterruptReason::Drained,
            tofu_exit: TofuExit::Killed,
            ..
        }]
    ));
    job.apply(&events[0]);
    assert_eq!(job.status, JobStatus::Interrupted);
    assert_eq!(run(&mut job, interrupt(2, TofuExit::Killed)), Ok(0));
    assert_eq!(
        run(&mut job, complete(2, Outcome::Succeeded)),
        Err(ReleaseJobError::Ended)
    );
}

#[test]
fn an_interrupted_event_from_before_tofu_exit_reads_as_unknown() {
    let old = serde_json::json!({
        "type": "interrupted", "fence": 2, "reason": "lease_expired",
        "at": "2026-12-03T12:00:00Z"
    });
    let event: ReleaseJobEvent = serde_json::from_value(old).unwrap();
    assert!(matches!(
        event,
        ReleaseJobEvent::Interrupted {
            tofu_exit: TofuExit::Unknown,
            ..
        }
    ));
}

fn interruption(kind: JobKind, attempt: i32, started: bool, prior: bool) -> Interruption {
    Interruption {
        kind,
        attempt,
        reason: InterruptReason::LeaseExpired,
        tofu_exit: TofuExit::Unknown,
        apply_started: started,
        prior_apply_started: prior,
    }
}

#[test]
fn the_retry_table() {
    use JobKind::{Apply, Plan};
    use RetryMode::{Replan, Rerun, Verify};
    let retry = |attempt, mode| RetryDecision::Retry { attempt, mode };
    let cases = [
        // (kind, attempt, apply started, an earlier attempt started applying) → decision
        ((Plan, 1, false, false), Some(retry(2, Replan))),
        ((Plan, 2, false, false), Some(retry(3, Replan))),
        ((Plan, 3, false, false), None),
        ((Apply, 1, false, false), Some(retry(2, Rerun))),
        ((Apply, 2, false, false), Some(retry(3, Rerun))),
        ((Apply, 3, false, false), None),
        ((Apply, 1, true, false), Some(retry(2, Verify))),
        ((Apply, 2, true, false), Some(retry(3, Verify))),
        ((Apply, 3, true, false), None),
        // at most one more attempt after any attempt that started applying
        ((Apply, 2, false, true), None),
        ((Apply, 2, true, true), None),
        ((Plan, 2, false, true), None),
    ];
    for ((kind, attempt, started, prior), expected) in cases {
        let decision = decide_retry(&interruption(kind, attempt, started, prior));
        match expected {
            Some(expected) => assert_eq!(
                decision, expected,
                "{kind:?} attempt {attempt}, started {started}, prior {prior}"
            ),
            None => assert!(
                matches!(&decision, RetryDecision::GiveUp { message }
                    if message.starts_with(&format!("interrupted {attempt} times; last: "))),
                "{kind:?} attempt {attempt}, started {started}, prior {prior}: {decision:?}"
            ),
        }
    }
}

#[test]
fn how_terraform_exited_does_not_change_the_decision_but_shows_in_the_message() {
    for tofu_exit in [TofuExit::Graceful, TofuExit::Killed, TofuExit::Unknown] {
        let mut last = interruption(JobKind::Apply, 1, true, false);
        last.tofu_exit = tofu_exit;
        assert_eq!(
            decide_retry(&last),
            RetryDecision::Retry {
                attempt: 2,
                mode: RetryMode::Verify
            }
        );
        last.attempt = MAX_ATTEMPTS;
        let RetryDecision::GiveUp { message } = decide_retry(&last) else {
            panic!("the cap gives up");
        };
        assert!(message.contains(tofu_exit.as_str()), "{message}");
    }
}

#[test]
fn a_plan_interrupted_then_an_apply_interrupted_after_it_started_gets_one_more_attempt() {
    let plan = decide_retry(&interruption(JobKind::Plan, 1, false, false));
    assert_eq!(
        plan,
        RetryDecision::Retry {
            attempt: 2,
            mode: RetryMode::Replan
        }
    );
    let apply = decide_retry(&interruption(JobKind::Apply, 2, true, false));
    assert_eq!(
        apply,
        RetryDecision::Retry {
            attempt: 3,
            mode: RetryMode::Verify
        }
    );
    assert!(matches!(
        decide_retry(&interruption(JobKind::Apply, 3, false, true)),
        RetryDecision::GiveUp { .. }
    ));
}
