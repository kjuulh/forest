mod grpc;

use forest_infrastructure::runtime::authorize::Authorizer;
use forest_persistence::repositories::notifications::{
    NotificationError, NotificationPreferenceRecord, Notifications,
};
use uuid::Uuid;

#[derive(Clone)]
pub struct GetNotificationPreferences {
    notifications: Notifications,
    auth: Authorizer,
}

impl GetNotificationPreferences {
    pub fn new(notifications: Notifications, auth: Authorizer) -> Self {
        Self {
            notifications,
            auth,
        }
    }

    pub async fn handle(
        &self,
        user_id: &Uuid,
    ) -> Result<Vec<NotificationPreferenceRecord>, NotificationError> {
        self.notifications.get_preferences(user_id).await
    }
}
