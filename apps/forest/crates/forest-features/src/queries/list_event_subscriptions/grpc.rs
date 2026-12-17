use forest_grpc_interface::{ListEventSubscriptionsRequest, ListEventSubscriptionsResponse};
use forest_grpc_mapping::event_subscriptions as wire;
use tonic::{Request, Response, Status};

use super::ListEventSubscriptions;

impl ListEventSubscriptions {
    pub async fn grpc(
        &self,
        request: Request<ListEventSubscriptionsRequest>,
    ) -> Result<Response<ListEventSubscriptionsResponse>, Status> {
        let actor = self.auth.actor(request.extensions())?;
        let req = request.into_inner();
        self.auth
            .require_org_member(&actor, &req.organisation)
            .await?;

        let records = self
            .handle(&req.organisation)
            .await
            .map_err(|e| wire::to_status(e, "list event subscriptions"))?;

        Ok(Response::new(ListEventSubscriptionsResponse {
            subscriptions: records.into_iter().map(wire::to_proto).collect(),
        }))
    }
}
