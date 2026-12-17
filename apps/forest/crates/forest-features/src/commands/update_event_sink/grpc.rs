use forest_grpc_interface::{UpdateEventSinkRequest, UpdateEventSinkResponse};
use forest_grpc_mapping::event_sinks as wire;
use tonic::{Request, Response, Status};

use super::UpdateEventSink;

impl UpdateEventSink {
    pub async fn grpc(
        &self,
        request: Request<UpdateEventSinkRequest>,
    ) -> Result<Response<UpdateEventSinkResponse>, Status> {
        let actor = self.auth.actor(request.extensions())?;
        let req = request.into_inner();
        self.auth
            .require_org_admin(&actor, &req.organisation)
            .await?;

        let by = self.actors.label(&actor).await;
        let changes = wire::changes(
            req.sink,
            req.credential,
            req.filters,
            req.mapping,
            req.enabled,
        );
        let sink = self
            .handle(
                &req.organisation,
                &req.name,
                changes,
                req.expected_revision,
                &by,
            )
            .await
            .map_err(wire::to_status)?;

        Ok(Response::new(UpdateEventSinkResponse {
            event_sink: Some(wire::to_proto(sink)),
        }))
    }
}
