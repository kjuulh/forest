mod grpc;

use forest_infrastructure::runtime::authorize::Authorizer;
use forest_persistence::repositories::notifications::{
    NotificationError, NotificationPreferenceRecord, Notifications,
};
use uuid::Uuid;

#[derive(Clone)]
pub struct SetNotificationPreference {
    notifications: Notifications,
    auth: Authorizer,
}

impl SetNotificationPreference {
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
        enabled: bool,
    ) -> Result<NotificationPreferenceRecord, NotificationError> {
        self.notifications
            .set_preference(user_id, notification_type, channel, enabled)
            .await
    }
}
