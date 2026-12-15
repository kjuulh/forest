use super::*;

const HEADER: &str = r#"{"type":"version","tofu":"1.13.11","ui":"1.2"}"#;
const PLAN: &str = r#"{"type":"change_summary","changes":{"add":1,"change":1,"import":1,"remove":1,"forget":0,"operation":"plan"}}"#;
const IMPORT: &str = r#"{"type":"change_summary","changes":{"add":0,"change":0,"import":1,"remove":0,"forget":0,"operation":"apply"}}"#;
const NOOP: &str = r#"{"type":"change_summary","changes":{"add":0,"change":0,"import":0,"remove":0,"forget":0,"operation":"apply"}}"#;
const REPLACE_AND_UPDATE: &str = r#"{"type":"change_summary","changes":{"add":1,"change":1,"import":1,"remove":1,"forget":0,"operation":"apply"}}"#;
const CREATE: &str = r#"{"type":"apply_complete","hook":{"action":"create","resource":{"addr":"sensitive-address"},"id_value":"sensitive-id"}}"#;
const DELETE: &str = r#"{"type":"apply_complete","hook":{"action":"delete"}}"#;
const UPDATE: &str = r#"{"type":"apply_complete","hook":{"action":"update"}}"#;

fn report(lines: &[&str], success: bool) -> Result<ApplyCounts, ApplySummaryError> {
    let mut output = ApplyOutput::default();
    for line in lines {
        let _ = output.observe(line.as_bytes());
    }
    output.finish(success)
}

#[test]
fn imports_come_only_from_the_completed_apply_and_replacement_has_two_legs() {
    let counts = report(&[HEADER, PLAN, IMPORT], true).unwrap();
    assert_eq!(
        counts,
        ApplyCounts {
            imported: 1,
            added: 0,
            changed: 0,
            destroyed: 0
        }
    );
    let counts = report(&[HEADER, DELETE, CREATE, UPDATE, REPLACE_AND_UPDATE], true).unwrap();
    assert_eq!(
        serde_json::to_value(counts).unwrap(),
        serde_json::json!({"imported":1,"added":1,"changed":1,"destroyed":1})
    );
}

#[test]
fn no_op_is_not_a_missing_result_or_a_copy_of_planned_counts() {
    assert_eq!(
        report(&[HEADER, PLAN], true),
        Err(ApplySummaryError::IncompleteApply)
    );
    assert_eq!(
        report(&[HEADER, PLAN, NOOP], true).unwrap(),
        ApplyCounts {
            imported: 0,
            added: 0,
            changed: 0,
            destroyed: 0
        }
    );
    assert_eq!(
        report(&[HEADER, CREATE, NOOP], true),
        Err(ApplySummaryError::CountMismatch)
    );
    assert_eq!(
        report(&[HEADER, REPLACE_AND_UPDATE], true),
        Err(ApplySummaryError::CountMismatch)
    );
}

#[test]
fn unsuccessful_process_or_error_after_terminal_counts_never_publishes() {
    let failure = r#"{"type":"apply_errored","hook":{"action":"create"}}"#;
    let warning =
        r#"{"type":"diagnostic","diagnostic":{"severity":"warning","detail":"sensitive-detail"}}"#;
    let error =
        r#"{"type":"diagnostic","diagnostic":{"severity":"error","detail":"sensitive-detail"}}"#;
    assert_eq!(
        report(&[HEADER, NOOP], false),
        Err(ApplySummaryError::FailedApply)
    );
    assert_eq!(
        report(&[HEADER, CREATE, failure], true),
        Err(ApplySummaryError::FailedApply)
    );
    assert_eq!(
        report(&[HEADER, NOOP, warning, error], true),
        Err(ApplySummaryError::FailedApply)
    );
    assert_eq!(
        report(&[HEADER, NOOP, warning], true),
        report(&[HEADER, NOOP], true)
    );
}

#[test]
fn rejects_unsupported_and_out_of_order_streams_without_echoing_input() {
    use ApplySummaryError::{InvalidRecord, UnsupportedAction, UnsupportedVersion};
    for (lines, expected) in [
        (
            vec![
                r#"{"type":"version","terraform":"1.15.9","ui":"1.2"}"#,
                NOOP,
            ],
            UnsupportedVersion,
        ),
        (
            vec![r#"{"type":"version","tofu":"1.13.11","ui":"1.3"}"#, NOOP],
            UnsupportedVersion,
        ),
        (
            vec![r#"{"type":"version","tofu":"1.99.0","ui":"1.2"}"#, NOOP],
            UnsupportedVersion,
        ),
        (vec![PLAN, HEADER, NOOP], UnsupportedVersion),
        (vec![HEADER, "sensitive-malformed", NOOP], InvalidRecord),
        (vec![HEADER, HEADER, NOOP], InvalidRecord),
        (vec![HEADER, NOOP, NOOP], InvalidRecord),
        (vec![HEADER, NOOP, CREATE], InvalidRecord),
        (
            vec![
                HEADER,
                r#"{"type":"change_summary","changes":{"operation":"apply","add":0,"change":0,"remove":0,"forget":0}}"#,
            ],
            InvalidRecord,
        ),
        (
            vec![
                HEADER,
                r#"{"type":"change_summary","changes":{"operation":"apply","add":0,"change":0,"remove":0,"import":0,"forget":1}}"#,
            ],
            UnsupportedAction,
        ),
        (
            vec![
                HEADER,
                r#"{"type":"apply_complete","hook":{"action":"sensitive-unknown"}}"#,
                NOOP,
            ],
            UnsupportedAction,
        ),
    ] {
        let error = report(&lines, true).unwrap_err();
        assert_eq!(error, expected);
        assert!(!error.to_string().contains("sensitive"));
    }
}
