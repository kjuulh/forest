use connectrpc::ErrorCode;

use super::*;

#[test]
fn every_change_error_keeps_its_code_message_and_reason() {
    let cases = [
        (
            ChangeError::Conflict,
            ErrorCode::Aborted,
            "projection settings changed; read the current revision before setting again",
            "projection_settings_conflict",
        ),
        (
            ChangeError::Invalid("generation must be positive"),
            ErrorCode::InvalidArgument,
            "generation must be positive",
            "invalid_projection_settings",
        ),
        (
            ChangeError::NotReady,
            ErrorCode::FailedPrecondition,
            "the projection generation has not reached its readiness barrier",
            "projection_generation_not_ready",
        ),
        (
            ChangeError::Store(anyhow::anyhow!("secret reason text")),
            ErrorCode::Internal,
            "could not access projection settings",
            "projection_settings_store_failed",
        ),
    ];
    for (error, code, message, reason) in cases {
        let error = to_connect_error(error);
        assert_eq!(error.code, code);
        assert_eq!(error.message.as_deref(), Some(message));
        let [detail] = error.details.as_slice() else {
            panic!("one error detail");
        };
        assert_eq!(detail.type_url, "forest.v1.ProjectionSettingsError");
        let expected = ErrorDetail::from_message(
            "forest.v1.ProjectionSettingsError",
            &wire::ProjectionSettingsError {
                reason: reason.into(),
                ..Default::default()
            },
        );
        assert_eq!(detail.value, expected.value);
    }
}

#[test]
fn settings_report_desired_effective_and_overrides() {
    let snapshot = Snapshot {
        revision: 3,
        values: Values {
            generation: Some(4),
            strong_reads: false,
            activate: true,
        },
    };
    let overrides = Overrides {
        strong_reads: Some(true),
        ..Overrides::default()
    };
    let settings = to_proto(snapshot, overrides);
    assert_eq!(settings.revision, 3);
    let desired = settings.desired.as_option().unwrap();
    assert_eq!(
        (desired.generation, desired.strong_reads, desired.activate),
        (Some(4), false, true)
    );
    let effective = settings.effective.as_option().unwrap();
    assert_eq!(
        (
            effective.generation,
            effective.strong_reads,
            effective.activate
        ),
        (Some(4), true, true)
    );
    let reported = settings.overrides.as_option().unwrap();
    assert_eq!(
        (
            reported.generation,
            reported.strong_reads,
            reported.activate,
            reported.disabled
        ),
        (None, Some(true), None, false)
    );
}

#[test]
fn with_no_settings_recorded_effective_reports_what_the_environment_selects() {
    let overrides = Overrides {
        generation: Some(5),
        activate: Some(true),
        ..Overrides::default()
    };
    let settings = to_proto(Snapshot::default(), overrides);
    assert_eq!(settings.revision, 0);
    let effective = settings.effective.as_option().unwrap();
    assert_eq!(
        (
            effective.generation,
            effective.strong_reads,
            effective.activate
        ),
        (Some(5), false, true)
    );
    let desired = settings.desired.as_option().unwrap();
    assert_eq!(
        (desired.generation, desired.strong_reads, desired.activate),
        (None, true, false)
    );
}
