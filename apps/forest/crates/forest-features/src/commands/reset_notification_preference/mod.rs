mod grpc;

use forest_infrastructure::runtime::authorize::Authorizer;
use forest_persistence::repositories::notifications::{NotificationError, Notifications};
use uuid::Uuid;

#[derive(Clone)]
pub struct ResetNotificationPreference {
    notifications: Notifications,
    auth: Authorizer,
}

impl ResetNotificationPreference {
    pub fn new(notifications: Notifications, auth: Authorizer) -> Self {
        Self {
            notifications,
            auth,
        }
    }

    pub async fn handle(
        &self,
        user_id: &Uuid,
        notification_type: &str,
        channel: &str,
    ) -> Result<(), NotificationError> {
        self.notifications
            .reset_preference(user_id, notification_type, channel)
            .await
    }
}
