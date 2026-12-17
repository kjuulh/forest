use anyhow::Context;
use forest_domain::approvals::notifications::{ApprovalNotification, ApprovalNotificationEvent};
use sqlx::PgConnection;

pub struct ApprovalNotificationRows;

impl ApprovalNotificationRows {
    async fn apply(
        event: &ApprovalNotificationEvent,
        _stream_id: &str,
        stream_version: i64,
        conn: &mut PgConnection,
    ) -> anyhow::Result<()> {
        match event {
            ApprovalNotificationEvent::Notified {
                organisation,
                approval_id,
                recipient_user_id,
                slack_team_id,
                slack_channel,
                slack_ts,
                at,
            } => {
                sqlx::query!(
                    r#"INSERT INTO approval_notifications
                       (organisation, approval_id, recipient_user_id, slack_team_id,
                        slack_channel, slack_ts, notified_at, stream_version)
                   VALUES ($1, $2, $3, $4, $5, $6, $7, $8)
                   ON CONFLICT (organisation, approval_id, recipient_user_id) DO UPDATE SET
                       slack_team_id = EXCLUDED.slack_team_id,
                       slack_channel = EXCLUDED.slack_channel,
                       slack_ts = EXCLUDED.slack_ts,
                       notified_at = EXCLUDED.notified_at,
                       stream_version = EXCLUDED.stream_version
                   WHERE approval_notifications.stream_version < EXCLUDED.stream_version"#,
                    organisation,
                    approval_id,
                    recipient_user_id,
                    slack_team_id,
                    slack_channel,
                    slack_ts,
                    at,
                    stream_version,
                )
                .execute(&mut *conn)
                .await
                .context("project approval notification")?;
            }
        }
        Ok(())
    }
}

projection_handler!(
    ApprovalNotificationRows,
    ApprovalNotification,
    ApprovalNotificationEvent
);
