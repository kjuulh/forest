use chrono::TimeZone;

use super::*;

fn at(minute: u32) -> DateTime<Utc> {
    Utc.with_ymd_and_hms(2026, 12, 16, 12, minute, 0).unwrap()
}

fn plan_then_deploy() -> [StageRun<'static>; 2] {
    [
        StageRun {
            stage_id: Some("deploy-iam-core"),
            queued_at: at(18),
        },
        StageRun {
            stage_id: Some("plan-iam-core"),
            queued_at: at(0),
        },
    ]
}

#[test]
fn a_block_belongs_to_the_latest_run_queued_before_it_was_written() {
    let runs = plan_then_deploy();
    assert_eq!(stage_of(&runs, at(1)), Some("plan-iam-core"));
    assert_eq!(stage_of(&runs, at(17)), Some("plan-iam-core"));
    assert_eq!(stage_of(&runs, at(18)), Some("deploy-iam-core"));
    assert_eq!(stage_of(&runs, at(40)), Some("deploy-iam-core"));
}

#[test]
fn a_block_older_than_every_run_belongs_to_the_first() {
    let runs = plan_then_deploy();
    assert_eq!(
        stage_of(&runs, at(0) - chrono::Duration::seconds(5)),
        Some("plan-iam-core")
    );
}

#[test]
fn a_release_without_stages_has_no_stage() {
    let direct = [StageRun {
        stage_id: None,
        queued_at: at(0),
    }];
    assert_eq!(stage_of(&direct, at(1)), None);
    assert_eq!(stage_of(&[], at(1)), None);
}
