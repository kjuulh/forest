use forest_grpc_interface::{AcknowledgeEventsRequest, AcknowledgeEventsResponse};
use forest_grpc_mapping::error::internal_message_status;
use tonic::{Request, Response, Status};

use super::AcknowledgeEvents;

impl AcknowledgeEvents {
    pub async fn grpc(
        &self,
        request: Request<AcknowledgeEventsRequest>,
    ) -> Result<Response<AcknowledgeEventsResponse>, Status> {
        let actor = self.auth.actor(request.extensions())?;
        let req = request.into_inner();
        self.auth
            .require_subscription_name_access(&actor, &req.subscription_name)?;
        if req.organisation.is_empty() {
            return Err(Status::invalid_argument("organisation is required"));
        }
        self.auth
            .require_org_member(&actor, &req.organisation)
            .await?;
        if req.subscription_name.is_empty() {
            return Err(Status::invalid_argument("subscription_name is required"));
        }
        if req.sequence <= 0 {
            return Err(Status::invalid_argument("sequence must be > 0"));
        }

        let cursor = self
            .handle(&req.organisation, &req.subscription_name, req.sequence)
            .await
            .map_err(|e| internal_message_status(format_args!("failed to acknowledge: {e:#}")))?;
        Ok(Response::new(AcknowledgeEventsResponse { cursor }))
    }
}
