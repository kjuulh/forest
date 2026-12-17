use forest_grpc_interface::{CreateEventSinkRequest, CreateEventSinkResponse};
use forest_grpc_mapping::event_sinks as wire;
use tonic::{Request, Response, Status};

use super::CreateEventSink;

impl CreateEventSink {
    pub async fn grpc(
        &self,
        request: Request<CreateEventSinkRequest>,
    ) -> Result<Response<CreateEventSinkResponse>, Status> {
        let actor = self.auth.actor(request.extensions())?;
        let req = request.into_inner();
        self.auth
            .require_org_admin(&actor, &req.organisation)
            .await?;

        let by = self.actors.label(&actor).await;
        let definition = wire::definition_from(req.definition)?;
        let sink = self
            .handle(&req.organisation, &req.name, definition, &by)
            .await
            .map_err(wire::to_status)?;
        tracing::info!(organisation = %req.organisation, name = %req.name, by = %by, "event sink created");

        Ok(Response::new(CreateEventSinkResponse {
            event_sink: Some(wire::to_proto(sink)),
        }))
    }
}
