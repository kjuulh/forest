mod error;
mod postgres;
mod records;

pub use error::NotificationError;
pub use postgres::PgNotifications;
pub use records::{Audience, NotificationPreferenceRecord, NotificationRecord, ReleaseContext};

use std::sync::Arc;

use async_trait::async_trait;
use uuid::Uuid;

#[async_trait]
pub trait NotificationRepository: Send + Sync {
    async fn create_notification(
        &self,
        notification_type: &str,
        title: &str,
        body: &str,
        organisation: &str,
        project: &str,
        release_context: &ReleaseContext,
    ) -> Result<Uuid, NotificationError>;

    async fn get_max_sequence(&self) -> Result<i64, NotificationError>;

    async fn list_recent_notifications(
        &self,
        audience: &Audience,
        organisation: Option<&str>,
        project: Option<&str>,
        limit: i64,
    ) -> Result<Vec<NotificationRecord>, NotificationError>;

    async fn poll_notifications(
        &self,
        audience: &Audience,
        after_sequence: i64,
        organisation: Option<&str>,
        project: Option<&str>,
        limit: i64,
    ) -> Result<Vec<NotificationRecord>, NotificationError>;

    async fn get_preferences(
        &self,
        user_id: &Uuid,
    ) -> Result<Vec<NotificationPreferenceRecord>, NotificationError>;

    /// A missing preference is already reset.
    async fn reset_preference(
        &self,
        user_id: &Uuid,
        notification_type: &str,
        channel: &str,
    ) -> Result<(), NotificationError>;

    async fn set_preference(
        &self,
        user_id: &Uuid,
        notification_type: &str,
        channel: &str,
        enabled: bool,
    ) -> Result<NotificationPreferenceRecord, NotificationError>;
}

#[derive(Clone)]
pub struct Notifications(Arc<dyn NotificationRepository>);

impl Notifications {
    pub fn new(repository: impl NotificationRepository + 'static) -> Self {
        Self(Arc::new(repository))
    }

    pub async fn create_notification(
        &self,
        notification_type: &str,
        title: &str,
        body: &str,
        organisation: &str,
        project: &str,
        release_context: &ReleaseContext,
    ) -> Result<Uuid, NotificationError> {
        self.0
            .create_notification(
                notification_type,
                title,
                body,
                organisation,
                project,
                release_context,
            )
            .await
    }

    pub async fn get_max_sequence(&self) -> Result<i64, NotificationError> {
        self.0.get_max_sequence().await
    }

    pub async fn list_recent_notifications(
        &self,
        audience: &Audience,
        organisation: Option<&str>,
        project: Option<&str>,
        limit: i64,
    ) -> Result<Vec<NotificationRecord>, NotificationError> {
        self.0
            .list_recent_notifications(audience, organisation, project, limit)
            .await
    }

    pub async fn poll_notifications(
        &self,
        audience: &Audience,
        after_sequence: i64,
        organisation: Option<&str>,
        project: Option<&str>,
        limit: i64,
    ) -> Result<Vec<NotificationRecord>, NotificationError> {
        self.0
            .poll_notifications(audience, after_sequence, organisation, project, limit)
            .await
    }

    pub async fn get_preferences(
        &self,
        user_id: &Uuid,
    ) -> Result<Vec<NotificationPreferenceRecord>, NotificationError> {
        self.0.get_preferences(user_id).await
    }

    pub async fn reset_preference(
        &self,
        user_id: &Uuid,
        notification_type: &str,
        channel: &str,
    ) -> Result<(), NotificationError> {
        self.0
            .reset_preference(user_id, notification_type, channel)
            .await
    }

    pub async fn set_preference(
        &self,
        user_id: &Uuid,
        notification_type: &str,
        channel: &str,
        enabled: bool,
    ) -> Result<NotificationPreferenceRecord, NotificationError> {
        self.0
            .set_preference(user_id, notification_type, channel, enabled)
            .await
    }
}
