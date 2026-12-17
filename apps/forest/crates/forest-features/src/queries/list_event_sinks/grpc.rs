use forest_domain::identity::Actor;
use forest_grpc_interface::{ListEventSinksRequest, ListEventSinksResponse};
use forest_grpc_mapping::event_sinks as wire;
use tonic::{Request, Response, Status};

use super::ListEventSinks;

impl ListEventSinks {
    pub async fn grpc(
        &self,
        request: Request<ListEventSinksRequest>,
    ) -> Result<Response<ListEventSinksResponse>, Status> {
        let actor = self.auth.actor(request.extensions())?;
        let req = request.into_inner();
        let organisation = if req.organisation.is_empty() {
            if !matches!(actor, Actor::ServiceAccount { .. }) {
                return Err(Status::permission_denied(
                    "listing every organisation's event sinks requires service account authentication",
                ));
            }
            None
        } else {
            self.auth
                .require_org_member(&actor, &req.organisation)
                .await?;
            Some(req.organisation.as_str())
        };

        let matching = wire::matching(req.matching.as_ref());
        let sinks = self
            .handle(organisation, matching)
            .await
            .map_err(wire::to_status)?;

        Ok(Response::new(ListEventSinksResponse {
            event_sinks: sinks.into_iter().map(wire::to_proto).collect(),
        }))
    }
}
