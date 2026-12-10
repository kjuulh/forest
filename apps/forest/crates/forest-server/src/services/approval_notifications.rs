use anyhow::Context;
use chrono::{DateTime, Utc};
use mire::{Command, EventStore};
use sqlx::PgConnection;
use uuid::Uuid;

use crate::domains::approval_notification::{
    ApprovalNotification, ApprovalNotificationEvent, RecordNotification, stream_id,
};

#[derive(Debug, Clone, PartialEq)]
pub struct Notification {
    pub organisation: String,
    pub approval_id: String,
    pub recipient_user_id: Uuid,
    pub slack_team_id: String,
    pub slack_channel: String,
    pub slack_ts: String,
    pub notified_at: DateTime<Utc>,
}

#[derive(Debug)]
pub enum Recorded {
    New(Notification),
    Earlier(Notification),
    UnknownApproval,
}

/// Records a recipient's DM for an approval of `organisation`. The first
/// delivery wins, and a writer that loses a race gets the winner's.
pub async fn record(events: &EventStore, command: RecordNotification) -> anyhow::Result<Recorded> {
    let id = stream_id(&command.approval_id, command.recipient_user_id);
    let organisation = command.organisation.clone();
    let approval_id = command.approval_id.clone();
    let recipient = command.recipient_user_id;

    let mut scope = events.begin_transaction().await?;
    let known = sqlx::query_scalar!(
        "SELECT EXISTS (SELECT 1 FROM approvals WHERE organisation = $1 AND id = $2)
           AS \"known!\"",
        organisation,
        approval_id,
    )
    .fetch_one(&mut **scope.tx())
    .await
    .context("look up the approval")?;
    if !known {
        return Ok(Recorded::UnknownApproval);
    }

    let mut root = scope.load_or_default::<ApprovalNotification>(&id).await?;
    let new = command
        .handle(&root.state)
        .unwrap_or_else(|never| match never {});
    let mut recorded = false;
    if new.is_empty() {
        drop(scope);
    } else {
        let base = root.version;
        root.record_many(new.clone());
        match scope.save(&mut root).await {
            Ok(()) => {
                for (offset, event) in new.iter().enumerate() {
                    apply_approval_notification(base + 1 + offset as i64, event, scope.tx())
                        .await?;
                }
                scope.commit().await?;
                recorded = true;
            }
            Err(mire::EventStoreError::ConcurrencyConflict { .. }) => drop(scope),
            Err(e) => return Err(e.into()),
        }
    }

    let saved = get(events.pool(), &organisation, &approval_id, recipient)
        .await?
        .context("a recorded delivery is projected")?;
    Ok(if recorded {
        Recorded::New(saved)
    } else {
        Recorded::Earlier(saved)
    })
}

pub async fn get(
    db: &sqlx::PgPool,
    organisation: &str,
    approval_id: &str,
    recipient_user_id: Uuid,
) -> anyhow::Result<Option<Notification>> {
    sqlx::query_as!(
        Notification,
        "SELECT organisation, approval_id, recipient_user_id, slack_team_id, slack_channel,
                slack_ts, notified_at
           FROM approval_notifications
          WHERE organisation = $1 AND approval_id = $2 AND recipient_user_id = $3",
        organisation,
        approval_id,
        recipient_user_id,
    )
    .fetch_optional(db)
    .await
    .context("load approval notification")
}

#[derive(Debug, Default)]
pub struct Filter {
    pub approval_id: Option<String>,
    pub recipient_user_id: Option<Uuid>,
    pub notified_since: Option<DateTime<Utc>>,
    pub limit: i64,
}

pub async fn list(
    db: &sqlx::PgPool,
    organisation: &str,
    filter: Filter,
) -> anyhow::Result<Vec<Notification>> {
    sqlx::query_as!(
        Notification,
        "SELECT organisation, approval_id, recipient_user_id, slack_team_id, slack_channel,
                slack_ts, notified_at
           FROM approval_notifications
          WHERE organisation = $1
            AND ($2::text IS NULL OR approval_id = $2)
            AND ($3::uuid IS NULL OR recipient_user_id = $3)
            AND ($4::timestamptz IS NULL OR notified_at >= $4)
          ORDER BY notified_at DESC, approval_id, recipient_user_id
          LIMIT $5",
        organisation,
        filter.approval_id,
        filter.recipient_user_id,
        filter.notified_since,
        filter.limit,
    )
    .fetch_all(db)
    .await
    .context("list approval notifications")
}

pub async fn apply_approval_notification(
    stream_version: i64,
    event: &ApprovalNotificationEvent,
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
