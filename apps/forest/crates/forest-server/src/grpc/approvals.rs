use forest_grpc_interface::{
    GetApprovalRequest, GetApprovalResponse, ListApprovalNotificationsRequest,
    ListApprovalNotificationsResponse, ListApprovalsRequest, ListApprovalsResponse,
    RecordApprovalNotificationRequest, RecordApprovalNotificationResponse,
    approval_service_server::ApprovalService,
};
use tonic::{Request, Response, Status};

use crate::state::ApprovalFeatures;

pub struct ApprovalsServer {
    pub features: ApprovalFeatures,
}

#[async_trait::async_trait]
impl ApprovalService for ApprovalsServer {
    async fn get_approval(
        &self,
        request: Request<GetApprovalRequest>,
    ) -> Result<Response<GetApprovalResponse>, Status> {
        self.features.get.grpc(request).await
    }

    async fn list_approvals(
        &self,
        request: Request<ListApprovalsRequest>,
    ) -> Result<Response<ListApprovalsResponse>, Status> {
        self.features.list.grpc(request).await
    }

    async fn record_approval_notification(
        &self,
        request: Request<RecordApprovalNotificationRequest>,
    ) -> Result<Response<RecordApprovalNotificationResponse>, Status> {
        self.features.record_notification.grpc(request).await
    }

    async fn list_approval_notifications(
        &self,
        request: Request<ListApprovalNotificationsRequest>,
    ) -> Result<Response<ListApprovalNotificationsResponse>, Status> {
        self.features.list_notifications.grpc(request).await
    }
}
