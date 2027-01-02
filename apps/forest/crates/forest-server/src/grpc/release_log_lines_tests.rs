//! Stored log blocks keep hiding output values across blocks of one attempt.

use super::*;

fn block(attempt: Uuid, lines: &[(LogChannel, &str)]) -> LogBlock {
    LogBlock {
        id: Uuid::new_v4(),
        release_attempt: attempt,
        release_intent_id: Uuid::nil(),
        destination_id: Uuid::nil(),
        log_lines: lines
            .iter()
            .map(|(channel, line)| LogLine {
                channel: *channel,
                line: line.to_string(),
                timestamp: 7,
            })
            .collect(),
        sequence: 0,
        created: chrono::Utc::now(),
    }
}

fn texts(lines: Vec<ReleaseLogLine>) -> Vec<String> {
    lines.into_iter().map(|l| l.line).collect()
}

#[test]
fn stored_logs_hide_stdout_values_across_blocks_of_one_attempt() {
    let mut logs = AttemptLogs::default();
    let attempt = Uuid::new_v4();
    let first = logs.shown(block(attempt, &[(LogChannel::Stdout, "Outputs:")]), "dev");
    let second = logs.shown(
        block(
            attempt,
            &[
                (LogChannel::Stdout, "token = \"SECRET\""),
                (LogChannel::Stderr, "warning = \"kept\""),
            ],
        ),
        "dev",
    );
    assert_eq!(texts(first), ["Outputs:"]);
    assert_eq!(second[0].timestamp, "7");
    assert_eq!(
        second[1].channel,
        i32::from(forest_grpc_interface::LogChannel::Stderr)
    );
    assert_eq!(
        texts(second),
        ["token = (value hidden)", "warning = \"kept\""]
    );
}

#[test]
fn another_attempt_starts_outside_any_outputs_section() {
    let mut logs = AttemptLogs::default();
    logs.shown(
        block(Uuid::new_v4(), &[(LogChannel::Stdout, "Outputs:")]),
        "dev",
    );
    let other = logs.shown(
        block(Uuid::new_v4(), &[(LogChannel::Stdout, "a = \"b\"")]),
        "dev",
    );
    assert_eq!(texts(other), ["a = \"b\""]);
}
