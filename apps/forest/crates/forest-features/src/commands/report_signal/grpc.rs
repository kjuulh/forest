use chrono::DateTime;
use forest_domain::release_signals::VALID_STATUSES;
use forest_grpc_interface::{ReportSignalRequest, ReportSignalResponse};
use forest_grpc_mapping::release_health::{parse_id, proto_status_to_string};
use forest_grpc_mapping::release_signals as wire;
use forest_persistence::repositories::release_signals::SignalRecord;
use tonic::{Request, Response, Status};

use super::ReportSignal;

impl ReportSignal {
    pub async fn grpc(
        &self,
        request: Request<ReportSignalRequest>,
    ) -> Result<Response<ReportSignalResponse>, Status> {
        let actor = self.auth.actor(request.extensions())?;
        let req = request.into_inner();

        self.auth
            .require_org_member(&actor, &req.organisation)
            .await?;

        let release_intent_id = parse_id("release_intent_id", &req.release_intent_id)?;

        self.auth
            .require_intent_in_project(release_intent_id, &req.organisation, &req.project)
            .await?;

        let release_id = parse_id("release_id", &req.release_id)?;

        let signal = req
            .signal
            .ok_or_else(|| Status::invalid_argument("signal is required"))?;

        if signal.name.trim().is_empty() {
            return Err(Status::invalid_argument(
                "signal.name is required — a gate waits on a signal by name",
            ));
        }
        if signal.destination.trim().is_empty() {
            return Err(Status::invalid_argument(
                "signal.destination is required — a signal is about a release on one destination",
            ));
        }

        let status = proto_status_to_string(signal.status).ok_or_else(|| {
            Status::invalid_argument(format!(
                "signal.status must be one of {VALID_STATUSES:?}, got {}",
                signal.status,
            ))
        })?;

        let observed_at = match DateTime::parse_from_rfc3339(&signal.observed_at) {
            Ok(dt) => dt.with_timezone(&chrono::Utc),
            Err(e) => {
                tracing::warn!(
                    observed_at = signal.observed_at,
                    reported_by = signal.reported_by,
                    "signal.observed_at is not RFC 3339 ({e}); dating it on arrival"
                );
                chrono::Utc::now()
            }
        };

        let record = SignalRecord {
            name: signal.name,
            status: status.to_string(),
            detail: signal.detail,
            destination_name: signal.destination,
            environment: signal.environment,
            reported_by: signal.reported_by,
            observed_at,
        };

        self.handle(
            release_intent_id,
            release_id,
            &req.organisation,
            &req.project,
            &record,
        )
        .await
        .map_err(|e| wire::to_status(e, "report signal"))?;

        tracing::debug!(
            project = req.project,
            destination = record.destination_name,
            signal = record.name,
            status = record.status,
            "release signal recorded"
        );

        Ok(Response::new(ReportSignalResponse {}))
    }
}
