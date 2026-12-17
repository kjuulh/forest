use std::sync::Arc;

use anyhow::Context;
use async_trait::async_trait;
use chrono::{DateTime, Utc};
use sqlx::PgPool;
use uuid::Uuid;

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

#[derive(Debug, Default)]
pub struct Filter {
    pub approval_id: Option<String>,
    pub recipient_user_id: Option<Uuid>,
    pub notified_since: Option<DateTime<Utc>>,
    pub limit: i64,
}

#[async_trait]
pub trait ApprovalNotificationReads: Send + Sync {
    async fn get(
        &self,
        organisation: &str,
        approval_id: &str,
        recipient_user_id: Uuid,
    ) -> anyhow::Result<Option<Notification>>;
    async fn list(&self, organisation: &str, filter: Filter) -> anyhow::Result<Vec<Notification>>;
}

#[derive(Clone)]
pub struct ApprovalNotifications(Arc<dyn ApprovalNotificationReads>);

impl ApprovalNotifications {
    pub fn new(reads: impl ApprovalNotificationReads + 'static) -> Self {
        Self(Arc::new(reads))
    }

    pub async fn get(
        &self,
        organisation: &str,
        approval_id: &str,
        recipient_user_id: Uuid,
    ) -> anyhow::Result<Option<Notification>> {
        self.0
            .get(organisation, approval_id, recipient_user_id)
            .await
    }

    pub async fn list(
        &self,
        organisation: &str,
        filter: Filter,
    ) -> anyhow::Result<Vec<Notification>> {
        self.0.list(organisation, filter).await
    }
}

pub struct PgApprovalNotifications(PgPool);

impl PgApprovalNotifications {
    pub fn new(pool: PgPool) -> Self {
        Self(pool)
    }
}

#[async_trait]
impl ApprovalNotificationReads for PgApprovalNotifications {
    async fn get(
        &self,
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
        .fetch_optional(&self.0)
        .await
        .context("load approval notification")
    }

    async fn list(&self, organisation: &str, filter: Filter) -> anyhow::Result<Vec<Notification>> {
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
        .fetch_all(&self.0)
        .await
        .context("list approval notifications")
    }
}
