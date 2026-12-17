use forest_grpc_interface::get_event_sink_request::Lookup as WireLookup;
use forest_grpc_interface::{GetEventSinkRequest, GetEventSinkResponse};
use forest_grpc_mapping::event_sinks as wire;
use tonic::{Request, Response, Status};

use super::{GetEventSink, Lookup};

impl GetEventSink {
    pub async fn grpc(
        &self,
        request: Request<GetEventSinkRequest>,
    ) -> Result<Response<GetEventSinkResponse>, Status> {
        let actor = self.auth.actor(request.extensions())?;
        let req = request.into_inner();
        self.auth
            .require_org_member(&actor, &req.organisation)
            .await?;

        let sink = match req.lookup {
            Some(WireLookup::Name(name)) => {
                self.handle(&req.organisation, Lookup::Name(&name)).await
            }
            Some(WireLookup::Id(id)) => {
                let id = wire::parse_id(&id)?;
                self.handle(&req.organisation, Lookup::Id(id)).await
            }
            None => return Err(Status::invalid_argument("a name or an id is required")),
        }
        .map_err(wire::to_status)?;

        Ok(Response::new(GetEventSinkResponse {
            event_sink: Some(wire::to_proto(sink)),
        }))
    }
}
