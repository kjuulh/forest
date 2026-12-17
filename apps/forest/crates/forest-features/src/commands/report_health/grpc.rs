use forest_grpc_interface::{ReportHealthRequest, ReportHealthResponse};
use forest_grpc_mapping::release_health as wire;
use forest_persistence::repositories::release_health::HealthTarget;
use tonic::{Request, Response, Status};

use super::ReportHealth;

impl ReportHealth {
    pub async fn grpc(
        &self,
        request: Request<ReportHealthRequest>,
    ) -> Result<Response<ReportHealthResponse>, Status> {
        let actor = self.auth.actor(request.extensions())?;
        let req = request.into_inner();
        self.auth
            .require_org_member(&actor, &req.organisation)
            .await?;
        let release_intent_id = wire::parse_id("release_intent_id", &req.release_intent_id)?;
        self.auth
            .require_intent_in_project(release_intent_id, &req.organisation, &req.project)
            .await?;

        let release_id = wire::parse_id("release_id", &req.release_id)?;
        let observation = req
            .observation
            .ok_or_else(|| Status::invalid_argument("observation is required"))?;
        let observation = wire::observation(observation);
        let target = HealthTarget {
            release_intent_id,
            release_id,
            destination_name: &req.destination,
            environment: &req.environment,
            organisation: &req.organisation,
            project: &req.project,
        };
        self.handle(&target, &observation)
            .await
            .map_err(wire::upsert_status)?;

        tracing::debug!(target: "forest_server::grpc::release_health",
            project = req.project,
            destination = req.destination,
            status = observation.status,
            "health observation recorded"
        );
        Ok(Response::new(ReportHealthResponse {}))
    }
}
