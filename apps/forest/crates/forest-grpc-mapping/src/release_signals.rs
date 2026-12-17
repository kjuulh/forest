use forest_grpc_interface::Signal;
use forest_persistence::repositories::release_signals::{ReleaseSignalsError, SignalRecord};
use tonic::Status;

use crate::error::internal_message_status;
use crate::release_health::status_string_to_proto;

pub fn to_proto(record: SignalRecord) -> Signal {
    Signal {
        status: status_string_to_proto(&record.status),
        name: record.name,
        detail: record.detail,
        destination: record.destination_name,
        environment: record.environment,
        observed_at: record.observed_at.to_rfc3339(),
        reported_by: record.reported_by,
    }
}

/// The store failure, on the wire. `report_signal` and `list_signals` prefixed the operation to the
/// store's own sentence (`report signal: report release signal`), and that message is what clients
/// read, so the operation stays in it.
pub fn to_status(error: ReleaseSignalsError, operation: &'static str) -> Status {
    let ReleaseSignalsError::Internal(error) = error;
    internal_message_status(format_args!("{operation}: {error}"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use forest_grpc_interface::HealthStatus;
    use tonic::Code;

    #[test]
    fn signal_wire_record_keeps_rfc3339_observed_at() {
        let wire = to_proto(SignalRecord {
            name: "rollout".into(),
            status: "DEGRADED".into(),
            detail: "2 attempts".into(),
            destination_name: "staging/eu-west-1".into(),
            environment: "staging".into(),
            reported_by: "forest/flux@1".into(),
            observed_at: "2026-12-17T01:02:03.456Z".parse().unwrap(),
        });
        assert_eq!(wire.status, HealthStatus::Degraded as i32);
        assert_eq!(wire.name, "rollout");
        assert_eq!(wire.detail, "2 attempts");
        assert_eq!(wire.destination, "staging/eu-west-1");
        assert_eq!(wire.environment, "staging");
        assert_eq!(wire.reported_by, "forest/flux@1");
        assert_eq!(wire.observed_at, "2026-12-17T01:02:03.456+00:00");
    }

    #[test]
    fn a_store_failure_keeps_the_operation_and_the_store_sentence() {
        for operation in ["report signal", "list signals"] {
            let status = to_status(anyhow::anyhow!("list release signals").into(), operation);
            let expected = format!("{operation}: list release signals");
            assert_eq!(
                (status.code(), status.message()),
                (Code::Internal, expected.as_str())
            );
        }
    }
}
