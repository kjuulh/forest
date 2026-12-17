use forest_features::{
    GetNotificationPreferences, GetUserNotificationPreferences, ListNotifications,
    ResetNotificationPreference, SetNotificationPreference,
};
use forest_infrastructure::runtime::authorize::Authorizer;
use forest_persistence::repositories::notifications::Notifications;

use crate::grpc::authorize::ServerAuthorizer;

use super::State;

pub(crate) struct NotificationFeatures {
    pub get_notification_preferences: GetNotificationPreferences,
    pub get_user_notification_preferences: GetUserNotificationPreferences,
    pub set_notification_preference: SetNotificationPreference,
    pub reset_notification_preference: ResetNotificationPreference,
    pub list_notifications: ListNotifications,
}

pub trait NotificationsState {
    fn notifications(&self) -> Notifications;
}

impl NotificationsState for State {
    fn notifications(&self) -> Notifications {
        self.notifications.clone()
    }
}

pub(crate) trait NotificationFeaturesState {
    fn notification_features(&self) -> NotificationFeatures;
}

impl NotificationFeaturesState for State {
    fn notification_features(&self) -> NotificationFeatures {
        let notifications = self.notifications();
        let auth = Authorizer::new(ServerAuthorizer::new(self.db.clone()));
        NotificationFeatures {
            get_notification_preferences: GetNotificationPreferences::new(
                notifications.clone(),
                auth.clone(),
            ),
            get_user_notification_preferences: GetUserNotificationPreferences::new(
                notifications.clone(),
                auth.clone(),
            ),
            set_notification_preference: SetNotificationPreference::new(
                notifications.clone(),
                auth.clone(),
            ),
            reset_notification_preference: ResetNotificationPreference::new(
                notifications.clone(),
                auth.clone(),
            ),
            list_notifications: ListNotifications::new(notifications, auth),
        }
    }
}
