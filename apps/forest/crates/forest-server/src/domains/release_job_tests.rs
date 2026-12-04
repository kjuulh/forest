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

#[test]
fn a_job_id_round_trips_and_rejects_anything_else() {
    let id = Uuid::now_v7();
    assert_eq!(parse_job_id(&job_id(id, 3)), Some((id, 3)));
    assert_eq!(parse_job_id("not-a-job"), None);
    assert_eq!(parse_job_id(&format!("{id}/x")), None);
}
