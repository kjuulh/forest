use forest_grpc_interface::{
    DestinationHealth, GetReleaseHealthResponse, HealthObservation, HealthStatus,
    ReleaseHealthEvent,
};
use forest_persistence::repositories::release_health::{
    HealthObservationRow, Observation, ReleaseHealthError,
};
use serde_json::Value;
use tonic::Status;
use uuid::Uuid;

use crate::error::internal_message_status;

#[allow(clippy::result_large_err)]
pub fn parse_id(field: &str, id: &str) -> Result<Uuid, Status> {
    Uuid::parse_str(id)
        .map_err(|error| Status::invalid_argument(format!("invalid {field}: {error}")))
}

pub fn upsert_status(error: ReleaseHealthError) -> Status {
    internal_message_status(format_args!("upsert observation: {error}"))
}

pub fn get_status(error: ReleaseHealthError) -> Status {
    internal_message_status(format_args!("get observations: {error}"))
}

pub fn observation(observation: HealthObservation) -> Observation {
    let report_status = |status| proto_status_to_string(status).unwrap_or("UNSPECIFIED");
    let resources: Vec<Value> = observation
        .resources
        .iter()
        .map(|r| {
            serde_json::json!({
                "kind": r.kind,
                "name": r.name,
                "namespace": r.namespace,
                "status": report_status(r.status),
                "message": r.message,
                "properties": r.properties,
            })
        })
        .collect();
    let status = report_status(observation.status);
    let json = serde_json::json!({
        "resources": resources,
        "observed_at": observation.observed_at,
        "status": status,
        "message": observation.message,
    });
    let observed_at = chrono::DateTime::parse_from_rfc3339(&observation.observed_at)
        .map(|dt| dt.with_timezone(&chrono::Utc))
        .unwrap_or_else(|_| chrono::Utc::now());

    Observation {
        json,
        status,
        message: observation.message.into(),
        observed_at,
    }
}

pub fn release_health(
    rows: Vec<HealthObservationRow>,
    aggregate: &str,
) -> GetReleaseHealthResponse {
    let destinations = rows
        .into_iter()
        .map(|row| DestinationHealth {
            destination: row.destination_name,
            environment: row.environment,
            latest_observation: None,
            status: status_string_to_proto(&row.status),
        })
        .collect();

    GetReleaseHealthResponse {
        destinations,
        aggregate_status: status_string_to_proto(aggregate),
    }
}

pub fn event(bytes: &[u8]) -> serde_json::Result<ReleaseHealthEvent> {
    let payload: Value = serde_json::from_slice(bytes)?;
    Ok(ReleaseHealthEvent {
        destination: payload["destination"].as_str().unwrap_or("").to_string(),
        environment: payload["environment"].as_str().unwrap_or("").to_string(),
        observation: None,
        status: status_string_to_proto(payload["status"].as_str().unwrap_or("UNSPECIFIED")),
    })
}

pub fn status_string_to_proto(s: &str) -> i32 {
    match s {
        "HEALTHY" => HealthStatus::Healthy as i32,
        "PROGRESSING" => HealthStatus::Progressing as i32,
        "DEGRADED" => HealthStatus::Degraded as i32,
        "UNHEALTHY" => HealthStatus::Unhealthy as i32,
        "MISSING" => HealthStatus::Missing as i32,
        _ => HealthStatus::Unspecified as i32,
    }
}

pub fn proto_status_to_string(status: i32) -> Option<&'static str> {
    match HealthStatus::try_from(status).ok()? {
        HealthStatus::Healthy => Some("HEALTHY"),
        HealthStatus::Progressing => Some("PROGRESSING"),
        HealthStatus::Degraded => Some("DEGRADED"),
        HealthStatus::Unhealthy => Some("UNHEALTHY"),
        HealthStatus::Missing => Some("MISSING"),
        HealthStatus::Unspecified => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn report_stores_unspecified_for_unknown_and_unset_statuses() {
        let stored = observation(HealthObservation {
            status: i32::MAX,
            resources: vec![Default::default()],
            observed_at: "2026-01-01T00:00:00Z".into(),
            ..Default::default()
        });

        assert_eq!(stored.status, "UNSPECIFIED");
        assert_eq!(stored.json["status"], "UNSPECIFIED");
        assert_eq!(stored.json["resources"][0]["status"], "UNSPECIFIED");
    }

    #[test]
    fn shared_conversion_leaves_unknown_and_unset_proto_statuses_absent() {
        assert_eq!(
            proto_status_to_string(HealthStatus::Unspecified as i32),
            None
        );
        assert_eq!(proto_status_to_string(i32::MAX), None);
        assert_eq!(
            status_string_to_proto("PENDING"),
            HealthStatus::Unspecified as i32
        );
    }
}
