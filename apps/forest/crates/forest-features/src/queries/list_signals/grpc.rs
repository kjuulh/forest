use forest_grpc_interface::{ListSignalsRequest, ListSignalsResponse};
use forest_grpc_mapping::release_health::parse_id;
use forest_grpc_mapping::release_signals as wire;
use tonic::{Request, Response, Status};

use super::ListSignals;

impl ListSignals {
    pub async fn grpc(
        &self,
        request: Request<ListSignalsRequest>,
    ) -> Result<Response<ListSignalsResponse>, Status> {
        let actor = self.auth.actor(request.extensions())?;
        let req = request.into_inner();

        let release_intent_id = parse_id("release_intent_id", &req.release_intent_id)?;

        self.auth
            .require_intent_access(&actor, release_intent_id)
            .await?;

        let records = self
            .handle(release_intent_id)
            .await
            .map_err(|e| wire::to_status(e, "list signals"))?;

        Ok(Response::new(ListSignalsResponse {
            signals: records.into_iter().map(wire::to_proto).collect(),
        }))
    }
}
