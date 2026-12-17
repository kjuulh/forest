use std::sync::Arc;

use anyhow::Context;
use async_trait::async_trait;
use sqlx::{PgConnection, PgPool};
use uuid::Uuid;

pub struct ApprovalRow {
    pub id: String,
    pub organisation: String,
    pub project: String,
    pub kind: String,
    pub intent_id: Uuid,
    pub stage_id: String,
    pub environment: String,
    pub release_slug: Option<String>,
    pub approvers: Vec<Uuid>,
    pub status: String,
    pub close_reason: Option<String>,
    pub resolved_by: Option<String>,
    pub resolved_by_user_id: Option<Uuid>,
    pub requested_at: chrono::DateTime<chrono::Utc>,
    pub resolved_at: Option<chrono::DateTime<chrono::Utc>>,
    pub annotation_metadata: Option<serde_json::Value>,
    pub source_user_id: Option<String>,
    pub actor_type: Option<String>,
}

pub struct Filter {
    pub project: Option<String>,
    pub open_only: bool,
    pub approver: Option<Uuid>,
    pub limit: i64,
    pub intents: Vec<Uuid>,
}

#[async_trait]
pub trait ApprovalReads: Send + Sync {
    async fn get(&self, organisation: &str, id: &str) -> anyhow::Result<Option<ApprovalRow>>;
    async fn list(&self, organisation: &str, filter: Filter) -> anyhow::Result<Vec<ApprovalRow>>;
}

#[derive(Clone)]
pub struct Approvals(Arc<dyn ApprovalReads>);

impl Approvals {
    pub fn new(reads: impl ApprovalReads + 'static) -> Self {
        Self(Arc::new(reads))
    }

    pub async fn get(&self, organisation: &str, id: &str) -> anyhow::Result<Option<ApprovalRow>> {
        self.0.get(organisation, id).await
    }

    pub async fn list(
        &self,
        organisation: &str,
        filter: Filter,
    ) -> anyhow::Result<Vec<ApprovalRow>> {
        self.0.list(organisation, filter).await
    }
}

pub struct PgApprovals(PgPool);

impl PgApprovals {
    pub fn new(pool: PgPool) -> Self {
        Self(pool)
    }
}

#[async_trait]
impl ApprovalReads for PgApprovals {
    async fn get(&self, organisation: &str, id: &str) -> anyhow::Result<Option<ApprovalRow>> {
        sqlx::query_as!(
            ApprovalRow,
            r#"SELECT ap.id, ap.organisation, ap.project, ap.kind, ap.intent_id, ap.stage_id,
                      ap.environment, ap.release_slug, ap.approvers, ap.status, ap.close_reason,
                      ap.resolved_by, ap.resolved_by_user_id, ap.requested_at, ap.resolved_at,
                      a.metadata AS "annotation_metadata?",
                      a.source->>'user_id' AS "source_user_id?",
                      a.actor_type AS "actor_type?"
               FROM approvals ap
               LEFT JOIN release_intents ri ON ri.id = ap.intent_id
               LEFT JOIN annotations a ON a.id = ri.annotation_id
               WHERE ap.organisation = $1 AND ap.id = $2"#,
            organisation,
            id,
        )
        .fetch_optional(&self.0)
        .await
        .context("load approval")
    }

    async fn list(&self, organisation: &str, filter: Filter) -> anyhow::Result<Vec<ApprovalRow>> {
        sqlx::query_as!(
            ApprovalRow,
            r#"SELECT ap.id, ap.organisation, ap.project, ap.kind, ap.intent_id, ap.stage_id,
                      ap.environment, ap.release_slug, ap.approvers, ap.status, ap.close_reason,
                      ap.resolved_by, ap.resolved_by_user_id, ap.requested_at, ap.resolved_at,
                      a.metadata AS "annotation_metadata?",
                      a.source->>'user_id' AS "source_user_id?",
                      a.actor_type AS "actor_type?"
               FROM approvals ap
               LEFT JOIN release_intents ri ON ri.id = ap.intent_id
               LEFT JOIN annotations a ON a.id = ri.annotation_id
               WHERE ap.organisation = $1
                 AND ($2::text IS NULL OR ap.project = $2)
                 AND (NOT $3 OR ap.status = 'open')
                 AND ($4::uuid IS NULL OR $4 = ANY(ap.approvers))
                 AND (cardinality($6::uuid[]) = 0 OR ap.intent_id = ANY($6))
               ORDER BY ap.requested_at DESC
               LIMIT $5"#,
            organisation,
            filter.project,
            filter.open_only,
            filter.approver,
            filter.limit,
            &filter.intents,
        )
        .fetch_all(&self.0)
        .await
        .context("list approvals")
    }
}

pub async fn exists_in(
    conn: &mut PgConnection,
    organisation: &str,
    approval_id: &str,
) -> anyhow::Result<bool> {
    sqlx::query_scalar!(
        "SELECT EXISTS (SELECT 1 FROM approvals WHERE organisation = $1 AND id = $2)
           AS \"known!\"",
        organisation,
        approval_id,
    )
    .fetch_one(conn)
    .await
    .context("look up the approval")
}
