use anyhow::Context;
use forest_grpc_interface::{ListApprovalNotificationsRequest, ListApprovalNotificationsResponse};
use forest_grpc_mapping::{approvals as wire, error::GrpcErrorExt};
use tonic::{Request, Response, Status};

use super::ListApprovalNotifications;

impl ListApprovalNotifications {
    pub async fn grpc(
        &self,
        request: Request<ListApprovalNotificationsRequest>,
    ) -> Result<Response<ListApprovalNotificationsResponse>, Status> {
        self.auth.require_authenticated(request.extensions())?;
        let actor = self.auth.actor(request.extensions())?;
        self.auth.require_service_account(&actor).await?;
        let req = request.into_inner();
        let (organisation, filter) = wire::notification_filter(req)?;
        let rows = self
            .handle(&organisation, filter)
            .await
            .context("list approval notifications")
            .to_internal_error()?;
        Ok(Response::new(ListApprovalNotificationsResponse {
            notifications: rows.into_iter().map(wire::notification).collect(),
        }))
    }
}
