mod grpc;

use forest_infrastructure::runtime::authorize::Authorizer;
use forest_persistence::repositories::approval_notifications::{
    ApprovalNotifications, Filter, Notification,
};

#[derive(Clone)]
pub struct ListApprovalNotifications {
    rows: ApprovalNotifications,
    auth: Authorizer,
}

impl ListApprovalNotifications {
    pub fn new(rows: ApprovalNotifications, auth: Authorizer) -> Self {
        Self { rows, auth }
    }

    pub async fn handle(
        &self,
        organisation: &str,
        filter: Filter,
    ) -> anyhow::Result<Vec<Notification>> {
        self.rows.list(organisation, filter).await
    }
}
