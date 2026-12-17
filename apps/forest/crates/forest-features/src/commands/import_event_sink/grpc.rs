use forest_grpc_interface::{ImportEventSinkRequest, ImportEventSinkResponse};
use forest_grpc_mapping::event_sinks as wire;
use tonic::{Request, Response, Status};

use super::ImportEventSink;

impl ImportEventSink {
    pub async fn grpc(
        &self,
        request: Request<ImportEventSinkRequest>,
    ) -> Result<Response<ImportEventSinkResponse>, Status> {
        self.auth.require_authenticated(request.extensions())?;
        let actor = self.auth.actor(request.extensions())?;
        self.auth.require_service_account(&actor).await?;
        let req = request.into_inner();

        let created_by = if req.created_by.trim().is_empty() {
            "service-account".to_string()
        } else {
            req.created_by.chars().take(256).collect()
        };
        let id = wire::parse_id(&req.id)?;
        let definition = wire::definition_from(req.definition)?;
        let (sink, imported) = self
            .handle(&req.organisation, &req.name, id, definition, &created_by)
            .await
            .map_err(wire::to_status)?;
        tracing::info!(organisation = %req.organisation, name = %req.name, id = %req.id, imported, "event sink import");

        Ok(Response::new(ImportEventSinkResponse {
            event_sink: sink.map(wire::to_proto),
            imported,
        }))
    }
}
