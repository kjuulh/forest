use anyhow::Context;
use async_trait::async_trait;
use sqlx::PgPool;
use uuid::Uuid;

use super::{
    Audience, NotificationError, NotificationPreferenceRecord, NotificationRecord,
    NotificationRepository, ReleaseContext,
};

pub struct PgNotifications {
    db: PgPool,
}

impl PgNotifications {
    pub fn new(db: PgPool) -> Self {
        Self { db }
    }
}

#[async_trait]
impl NotificationRepository for PgNotifications {
    async fn create_notification(
        &self,
        notification_type: &str,
        title: &str,
        body: &str,
        organisation: &str,
        project: &str,
        release_context: &ReleaseContext,
    ) -> Result<Uuid, NotificationError> {
        let context_json = serde_json::to_value(release_context).context("serialize context")?;

        let rec = sqlx::query!(
            r#"
            INSERT INTO notifications (
                notification_type, title, body,
                organisation, project, release_context
            ) VALUES ($1, $2, $3, $4, $5, $6)
            RETURNING id
            "#,
            notification_type,
            title,
            body,
            organisation,
            project,
            context_json,
        )
        .fetch_one(&self.db)
        .await
        .context("create notification")?;

        Ok(rec.id)
    }

    async fn get_max_sequence(&self) -> Result<i64, NotificationError> {
        let rec = sqlx::query!(r#"SELECT COALESCE(MAX(sequence), 0) as "max!" FROM notifications"#)
            .fetch_one(&self.db)
            .await
            .context("get max notification sequence")?;

        Ok(rec.max)
    }

    async fn list_recent_notifications(
        &self,
        audience: &Audience,
        organisation: Option<&str>,
        project: Option<&str>,
        limit: i64,
    ) -> Result<Vec<NotificationRecord>, NotificationError> {
        let reader = audience.reader();
        let owner = audience.owner_filter();

        let recs = sqlx::query_as!(
            NotificationRow,
            r#"
            SELECT
                n.id,
                n.sequence,
                n.notification_type,
                n.title,
                n.body,
                n.organisation,
                n.project,
                n.release_context,
                n.created_at
            FROM notifications n
            WHERE ($1::text IS NULL OR n.organisation = $1)
              AND ($2::text IS NULL OR n.project = $2)
              AND NOT EXISTS (
                  SELECT 1 FROM notification_preferences np
                  WHERE np.user_id = $3
                    AND np.notification_type = n.notification_type
                    AND np.channel = 'CLI'
                    AND np.enabled = false
              )
              AND ($4::text IS NULL OR n.release_context->>'source_user_id' = $4)
            ORDER BY n.sequence DESC
            LIMIT $5
            "#,
            organisation,
            project,
            reader,
            owner,
            limit,
        )
        .fetch_all(&self.db)
        .await
        .context("list recent notifications")?;

        Ok(recs.into_iter().map(NotificationRecord::from).collect())
    }

    async fn poll_notifications(
        &self,
        audience: &Audience,
        after_sequence: i64,
        organisation: Option<&str>,
        project: Option<&str>,
        limit: i64,
    ) -> Result<Vec<NotificationRecord>, NotificationError> {
        let reader = audience.reader();
        let owner = audience.owner_filter();

        let recs = sqlx::query_as!(
            NotificationRow,
            r#"
            SELECT
                n.id,
                n.sequence,
                n.notification_type,
                n.title,
                n.body,
                n.organisation,
                n.project,
                n.release_context,
                n.created_at
            FROM notifications n
            WHERE n.sequence > $1
              AND ($2::text IS NULL OR n.organisation = $2)
              AND ($3::text IS NULL OR n.project = $3)
              AND NOT EXISTS (
                  SELECT 1 FROM notification_preferences np
                  WHERE np.user_id = $4
                    AND np.notification_type = n.notification_type
                    AND np.channel = 'CLI'
                    AND np.enabled = false
              )
              AND ($5::text IS NULL OR n.release_context->>'source_user_id' = $5)
            ORDER BY n.sequence ASC
            LIMIT $6
            "#,
            after_sequence,
            organisation,
            project,
            reader,
            owner,
            limit,
        )
        .fetch_all(&self.db)
        .await
        .context("poll notifications")?;

        Ok(recs.into_iter().map(NotificationRecord::from).collect())
    }

    async fn get_preferences(
        &self,
        user_id: &Uuid,
    ) -> Result<Vec<NotificationPreferenceRecord>, NotificationError> {
        let recs = sqlx::query_as!(
            NotificationPreferenceRecord,
            r#"
            SELECT id, user_id, notification_type, channel, enabled
            FROM notification_preferences
            WHERE user_id = $1
            "#,
            user_id,
        )
        .fetch_all(&self.db)
        .await
        .context("get notification preferences")?;

        Ok(recs)
    }

    async fn reset_preference(
        &self,
        user_id: &Uuid,
        notification_type: &str,
        channel: &str,
    ) -> Result<(), NotificationError> {
        sqlx::query!(
            r#"
            DELETE FROM notification_preferences
            WHERE user_id = $1 AND notification_type = $2 AND channel = $3
            "#,
            user_id,
            notification_type,
            channel,
        )
        .execute(&self.db)
        .await
        .context("reset notification preference")?;

        Ok(())
    }

    async fn set_preference(
        &self,
        user_id: &Uuid,
        notification_type: &str,
        channel: &str,
        enabled: bool,
    ) -> Result<NotificationPreferenceRecord, NotificationError> {
        let rec = sqlx::query_as!(
            NotificationPreferenceRecord,
            r#"
            INSERT INTO notification_preferences (user_id, notification_type, channel, enabled)
            VALUES ($1, $2, $3, $4)
            ON CONFLICT (user_id, notification_type, channel)
            DO UPDATE SET enabled = EXCLUDED.enabled, updated_at = now()
            RETURNING id, user_id, notification_type, channel, enabled
            "#,
            user_id,
            notification_type,
            channel,
            enabled,
        )
        .fetch_one(&self.db)
        .await
        .context("set notification preference")?;

        Ok(rec)
    }
}

struct NotificationRow {
    id: Uuid,
    sequence: i64,
    notification_type: String,
    title: String,
    body: String,
    organisation: String,
    project: String,
    release_context: serde_json::Value,
    created_at: chrono::DateTime<chrono::Utc>,
}

impl From<NotificationRow> for NotificationRecord {
    fn from(row: NotificationRow) -> Self {
        Self {
            id: row.id,
            sequence: row.sequence,
            notification_type: row.notification_type,
            title: row.title,
            body: row.body,
            organisation: row.organisation,
            project: row.project,
            release_context: serde_json::from_value(row.release_context).unwrap_or_default(),
            created_at: row.created_at,
        }
    }
}
