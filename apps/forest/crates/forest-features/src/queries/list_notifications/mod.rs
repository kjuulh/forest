mod grpc;

use forest_infrastructure::runtime::authorize::Authorizer;
use forest_persistence::repositories::notifications::{
    Audience, NotificationError, NotificationRecord, Notifications,
};

#[derive(Clone)]
pub struct ListNotifications {
    notifications: Notifications,
    auth: Authorizer,
}

impl ListNotifications {
    pub fn new(notifications: Notifications, auth: Authorizer) -> Self {
        Self {
            notifications,
            auth,
        }
    }

    pub async fn handle(
        &self,
        audience: &Audience,
        organisation: Option<&str>,
        project: Option<&str>,
        limit: i64,
    ) -> Result<Vec<NotificationRecord>, NotificationError> {
        self.notifications
            .list_recent_notifications(audience, organisation, project, limit)
            .await
    }
}
