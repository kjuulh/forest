use forest_grpc_interface::{OrgEvent, SubscribeDurableRequest};
use forest_grpc_mapping::error::internal_message_status;
use tokio_stream::wrappers::ReceiverStream;
use tonic::{Request, Response, Status};

use super::{SubscribeDurable, SubscribeDurableError};
use crate::queries::subscribe_events::grpc::spawn_stream;

impl SubscribeDurable {
    pub async fn grpc(
        &self,
        request: Request<SubscribeDurableRequest>,
    ) -> Result<Response<ReceiverStream<Result<OrgEvent, Status>>>, Status> {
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

        let stream = self
            .handle(req.organisation, &req.subscription_name)
            .await
            .map_err(|e| match e {
                SubscribeDurableError::Load(error) => {
                    internal_message_status(format_args!("failed to load subscription: {error:#}"))
                }
                SubscribeDurableError::NotFound => Status::not_found(e.to_string()),
                SubscribeDurableError::Inactive(_) => Status::failed_precondition(e.to_string()),
            })?;
        Ok(Response::new(spawn_stream(stream)))
    }
}
