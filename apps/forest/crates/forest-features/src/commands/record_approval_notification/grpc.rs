use anyhow::Context;
use forest_grpc_interface::{
    RecordApprovalNotificationRequest, RecordApprovalNotificationResponse,
};
use forest_grpc_mapping::{approvals as wire, error::GrpcErrorExt};
use tonic::{Request, Response, Status};

use super::RecordApprovalNotification;

impl RecordApprovalNotification {
    pub async fn grpc(
        &self,
        request: Request<RecordApprovalNotificationRequest>,
    ) -> Result<Response<RecordApprovalNotificationResponse>, Status> {
        self.auth.require_authenticated(request.extensions())?;
        let actor = self.auth.actor(request.extensions())?;
        self.auth.require_service_account(&actor).await?;
        let req = request.into_inner();
        let command = wire::record_notification(req, || self.clock.now())?;
        let (notification, recorded) = self
            .handle(command)
            .await
            .context("record approval notification")
            .to_internal_error()?
            .ok_or_else(wire::approval_not_found)?;
        Ok(Response::new(RecordApprovalNotificationResponse {
            notification: Some(wire::notification(notification)),
            recorded,
        }))
    }
}
