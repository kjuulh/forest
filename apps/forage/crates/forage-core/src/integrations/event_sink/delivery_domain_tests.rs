use mire::{AggregateRoot, Command};
use serde_json::json;

use super::*;

fn at(s: &str) -> DateTime<Utc> {
    format!("2026-12-02T{s}Z").parse().unwrap()
}

fn enqueue() -> DeliveryCommand {
    DeliveryCommand::Enqueue {
        delivery_id: "d1".into(),
        organisation: "acme".into(),
        integration_id: "i1".into(),
        event_id: "e1".into(),
        event_type: "deployment.succeeded".into(),
        payload: json!({"id": "e1"}),
        is_test: false,
        at: at("10:00:00"),
    }
}

fn record(attempt: i32, result: AttemptResult) -> DeliveryCommand {
    DeliveryCommand::RecordAttempt {
        attempt,
        result,
        at: at("10:01:00"),
    }
}

fn run(
    root: &mut AggregateRoot<DeliveryState>,
    cmd: DeliveryCommand,
) -> Result<usize, DeliveryCommandError> {
    let events = cmd.handle(&root.state)?;
    let n = events.len();
    root.record_many(events);
    Ok(n)
}

fn enqueued() -> AggregateRoot<DeliveryState> {
    let mut root = AggregateRoot::<DeliveryState>::new("d1");
    run(&mut root, enqueue()).unwrap();
    root
}

#[test]
fn enqueueing_twice_records_one_delivery() {
    let mut root = enqueued();

    assert_eq!(run(&mut root, enqueue()), Ok(0));
    assert_eq!(root.state.status(), Some(EventDeliveryStatus::Pending));
}

#[test]
fn a_retryable_failure_schedules_the_next_attempt() {
    let mut root = enqueued();

    run(
        &mut root,
        record(
            1,
            AttemptResult::Retry {
                status_code: Some(503),
                error: "sink answered 503".into(),
                next_attempt_at: at("10:02:00"),
            },
        ),
    )
    .unwrap();

    assert_eq!(root.state.status(), Some(EventDeliveryStatus::Retrying));
    assert_eq!(root.state.attempts, 1);
    assert_eq!(root.state.next_attempt_at, Some(at("10:02:00")));
    assert_eq!(root.state.first_attempt_at, Some(at("10:01:00")));
}

#[test]
fn a_stale_attempt_cannot_overwrite_a_newer_one() {
    let mut root = enqueued();
    run(
        &mut root,
        record(
            2,
            AttemptResult::Retry {
                status_code: None,
                error: "timeout".into(),
                next_attempt_at: at("10:05:00"),
            },
        ),
    )
    .unwrap();

    let stale = run(
        &mut root,
        record(1, AttemptResult::Delivered { status_code: 200 }),
    );

    assert_eq!(
        stale,
        Err(DeliveryCommandError::StaleAttempt {
            attempt: 1,
            recorded: 2
        })
    );
}

#[test]
fn a_terminal_delivery_takes_no_more_attempts() {
    let mut root = enqueued();
    run(
        &mut root,
        record(1, AttemptResult::Delivered { status_code: 202 }),
    )
    .unwrap();

    let again = run(
        &mut root,
        record(2, AttemptResult::Delivered { status_code: 202 }),
    );

    assert_eq!(again, Err(DeliveryCommandError::NotDue));
    assert_eq!(root.state.delivered_at, Some(at("10:01:00")));
}

#[test]
fn only_failed_or_skipped_deliveries_can_be_resent() {
    let mut root = enqueued();
    let resend = || DeliveryCommand::RequestResend {
        by: "alice".into(),
        at: at("11:00:00"),
    };

    assert_eq!(
        run(&mut root, resend()),
        Err(DeliveryCommandError::NotResendable)
    );

    run(
        &mut root,
        record(
            1,
            AttemptResult::Failed {
                status_code: Some(401),
                reason: "sink answered 401".into(),
            },
        ),
    )
    .unwrap();
    assert_eq!(run(&mut root, resend()), Ok(1));
    assert_eq!(root.state.status(), Some(EventDeliveryStatus::Pending));
    assert_eq!(
        root.state.first_attempt_at, None,
        "a resend starts a fresh retry window"
    );
}

#[test]
fn a_skip_is_terminal_and_resendable() {
    let mut root = enqueued();
    run(&mut root, record(1, AttemptResult::Skipped)).unwrap();

    assert_eq!(root.state.status(), Some(EventDeliveryStatus::Skipped));
}

#[test]
fn delivery_ids_are_deterministic_per_integration_and_event() {
    assert_eq!(delivery_id("i1", "e1"), delivery_id("i1", "e1"));
    assert_ne!(delivery_id("i1", "e1"), delivery_id("i2", "e1"));
    assert_ne!(delivery_id("i1", "e1"), delivery_id("i1", "e2"));
    assert_ne!(test_delivery_id(), test_delivery_id());
}

#[test]
fn events_round_trip_through_serde() {
    let event = DeliveryEvent::AttemptFailed {
        attempt: 3,
        status_code: Some(429),
        error: "sink answered 429".into(),
        next_attempt_at: at("10:30:00"),
        at: at("10:00:00"),
    };
    let json = serde_json::to_value(&event).unwrap();

    assert_eq!(json["type"], "attempt_failed");
    assert_eq!(
        serde_json::from_value::<DeliveryEvent>(json).unwrap(),
        event
    );
}
