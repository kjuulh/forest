use forest_grpc_interface::{DeleteEventSinkRequest, DeleteEventSinkResponse};
use forest_grpc_mapping::event_sinks as wire;
use tonic::{Request, Response, Status};

use super::DeleteEventSink;

impl DeleteEventSink {
    pub async fn grpc(
        &self,
        request: Request<DeleteEventSinkRequest>,
    ) -> Result<Response<DeleteEventSinkResponse>, Status> {
        let actor = self.auth.actor(request.extensions())?;
        let req = request.into_inner();
        self.auth
            .require_org_admin(&actor, &req.organisation)
            .await?;

        let by = self.actors.label(&actor).await;
        self.handle(&req.organisation, &req.name, &by)
            .await
            .map_err(wire::to_status)?;
        tracing::info!(organisation = %req.organisation, name = %req.name, by = %by, "event sink deleted");

        Ok(Response::new(DeleteEventSinkResponse {}))
    }
}
