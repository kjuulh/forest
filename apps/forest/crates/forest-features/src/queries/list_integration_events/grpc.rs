use forest_grpc_interface::{ListIntegrationEventsRequest, ListIntegrationEventsResponse};
use forest_grpc_mapping::events::integration_event;
use tonic::{Request, Response, Status};

use super::ListIntegrationEvents;

impl ListIntegrationEvents {
    pub async fn grpc(
        &self,
        request: Request<ListIntegrationEventsRequest>,
    ) -> Result<Response<ListIntegrationEventsResponse>, Status> {
        let actor = self.auth.actor(request.extensions())?;
        let req = request.into_inner();
        if req.organisation.is_empty() {
            return Err(Status::invalid_argument("organisation is required"));
        }
        self.auth
            .require_org_member(&actor, &req.organisation)
            .await?;

        let project = (!req.project.is_empty()).then_some(req.project.as_str());
        let events = self.handle(&req.organisation, project, req.limit).await.map_err(|e| {
            tracing::error!(target: "forest_server::grpc::events", "list integration events: {e:#}");
            Status::internal("failed to list integration events")
        })?;
        Ok(Response::new(ListIntegrationEventsResponse {
            events: events.into_iter().map(integration_event).collect(),
        }))
    }
}
