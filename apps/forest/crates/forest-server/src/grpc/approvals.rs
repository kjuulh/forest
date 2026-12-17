use std::collections::HashMap;

use anyhow::Context;
use forest_grpc_interface::{approval_service_server::ApprovalService, *};
use tonic::{Request, Response, Status};
use uuid::Uuid;

use forest_grpc_mapping::error::GrpcErrorExt;

use crate::{
    domains::approval_notification::RecordNotification,
    grpc::authorize,
    services::approval_notifications::{self, Notification, Recorded},
    services::release_owner,
    state::State,
};

const MAX_SLACK_REF: usize = 64;

pub struct ApprovalsServer {
    pub state: State,
}

struct Row {
    id: String,
    organisation: String,
    project: String,
    kind: String,
    intent_id: Uuid,
    stage_id: String,
    environment: String,
    release_slug: Option<String>,
    approvers: Vec<Uuid>,
    status: String,
    close_reason: Option<String>,
    resolved_by: Option<String>,
    resolved_by_user_id: Option<Uuid>,
    requested_at: chrono::DateTime<chrono::Utc>,
    resolved_at: Option<chrono::DateTime<chrono::Utc>>,
    annotation_metadata: Option<serde_json::Value>,
    source_user_id: Option<String>,
    actor_type: Option<String>,
}

fn to_proto(r: Row) -> forest_grpc_interface::Approval {
    let metadata: HashMap<String, String> = r
        .annotation_metadata
        .and_then(|m| serde_json::from_value(m).ok())
        .unwrap_or_default();
    let (source, actor) = (r.source_user_id.as_deref(), r.actor_type.as_deref());
    let author_user_id =
        release_owner::personal_recipient(&metadata, source, actor).unwrap_or_default();
    let author_attribution =
        release_owner::personal_recipient_attribution(&metadata, source, actor).unwrap_or_default();
    forest_grpc_interface::Approval {
        id: r.id,
        organisation: r.organisation,
        project: r.project,
        kind: r.kind,
        release_intent_id: r.intent_id.to_string(),
        stage_id: r.stage_id,
        environment: r.environment,
        release_slug: r.release_slug.unwrap_or_default(),
        approvers: r.approvers.iter().map(Uuid::to_string).collect(),
        status: r.status,
        close_reason: r.close_reason.unwrap_or_default(),
        resolved_by: r.resolved_by.unwrap_or_default(),
        resolved_by_user_id: r
            .resolved_by_user_id
            .map(|u| u.to_string())
            .unwrap_or_default(),
        requested_at: r.requested_at.to_rfc3339(),
        resolved_at: r.resolved_at.map(|t| t.to_rfc3339()).unwrap_or_default(),
        author_user_id,
        author_attribution,
    }
}

fn notification_to_proto(n: Notification) -> forest_grpc_interface::ApprovalNotification {
    forest_grpc_interface::ApprovalNotification {
        organisation: n.organisation,
        approval_id: n.approval_id,
        recipient_user_id: n.recipient_user_id.to_string(),
        slack_team_id: n.slack_team_id,
        slack_channel: n.slack_channel,
        slack_ts: n.slack_ts,
        notified_at: n.notified_at.to_rfc3339(),
    }
}

fn slack_ref(name: &str, value: String) -> Result<String, Status> {
    if value.is_empty() || value.len() > MAX_SLACK_REF {
        return Err(Status::invalid_argument(format!(
            "{name} is required and at most {MAX_SLACK_REF} bytes"
        )));
    }
    Ok(value)
}

fn limit(n: i32) -> Result<i64, Status> {
    match n {
        0 => Ok(50),
        n if n < 0 => Err(Status::invalid_argument("limit cannot be negative")),
        n => Ok(i64::from(n.min(200))),
    }
}

#[async_trait::async_trait]
impl ApprovalService for ApprovalsServer {
    async fn get_approval(
        &self,
        request: Request<GetApprovalRequest>,
    ) -> Result<Response<GetApprovalResponse>, Status> {
        let actor = authorize::extract_actor(&request)?;
        let req = request.into_inner();
        authorize::require_org_access(
            &self.state.db,
            &actor,
            &req.organisation,
            authorize::OrgRole::Member,
        )
        .await?;

        let row = sqlx::query_as!(
            Row,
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
            req.organisation,
            req.id,
        )
        .fetch_optional(&self.state.db)
        .await
        .context("load approval")
        .to_internal_error()?
        .ok_or_else(|| Status::not_found("approval not found"))?;

        Ok(Response::new(GetApprovalResponse {
            approval: Some(to_proto(row)),
        }))
    }

    async fn list_approvals(
        &self,
        request: Request<ListApprovalsRequest>,
    ) -> Result<Response<ListApprovalsResponse>, Status> {
        let actor = authorize::extract_actor(&request)?;
        let req = request.into_inner();
        authorize::require_org_access(
            &self.state.db,
            &actor,
            &req.organisation,
            authorize::OrgRole::Member,
        )
        .await?;

        let approver = match req.approver_user_id.as_str() {
            "" => None,
            id => Some(
                Uuid::parse_str(id)
                    .map_err(|_| Status::invalid_argument("approver_user_id is a UUID"))?,
            ),
        };
        let project = (!req.project.is_empty()).then_some(req.project);
        let limit = limit(req.limit)?;
        let intents = req
            .release_intent_ids
            .iter()
            .map(|id| Uuid::parse_str(id))
            .collect::<Result<Vec<_>, _>>()
            .map_err(|_| Status::invalid_argument("release_intent_ids are UUIDs"))?;

        let rows = sqlx::query_as!(
            Row,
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
            req.organisation,
            project,
            req.open_only,
            approver,
            limit,
            &intents,
        )
        .fetch_all(&self.state.db)
        .await
        .context("list approvals")
        .to_internal_error()?;

        Ok(Response::new(ListApprovalsResponse {
            approvals: rows.into_iter().map(to_proto).collect(),
        }))
    }

    async fn record_approval_notification(
        &self,
        request: Request<RecordApprovalNotificationRequest>,
    ) -> Result<Response<RecordApprovalNotificationResponse>, Status> {
        authorize::unauthenticated_actor(&request)
            .require_authenticated()?
            .require_service_account()?;
        let req = request.into_inner();
        if req.organisation.is_empty() || req.approval_id.is_empty() {
            return Err(Status::invalid_argument(
                "organisation and approval_id are required",
            ));
        }
        let recipient_user_id = Uuid::parse_str(&req.recipient_user_id)
            .map_err(|_| Status::invalid_argument("recipient_user_id is a UUID"))?;
        let command = RecordNotification {
            organisation: req.organisation,
            approval_id: req.approval_id,
            recipient_user_id,
            slack_team_id: slack_ref("slack_team_id", req.slack_team_id)?,
            slack_channel: slack_ref("slack_channel", req.slack_channel)?,
            slack_ts: slack_ref("slack_ts", req.slack_ts)?,
            at: chrono::Utc::now(),
        };

        let (notification, recorded) =
            match approval_notifications::record(&self.state.event_store, command)
                .await
                .context("record approval notification")
                .to_internal_error()?
            {
                Recorded::New(n) => (n, true),
                Recorded::Earlier(n) => (n, false),
                Recorded::UnknownApproval => {
                    return Err(Status::not_found("approval not found"));
                }
            };
        Ok(Response::new(RecordApprovalNotificationResponse {
            notification: Some(notification_to_proto(notification)),
            recorded,
        }))
    }

    async fn list_approval_notifications(
        &self,
        request: Request<ListApprovalNotificationsRequest>,
    ) -> Result<Response<ListApprovalNotificationsResponse>, Status> {
        authorize::unauthenticated_actor(&request)
            .require_authenticated()?
            .require_service_account()?;
        let req = request.into_inner();
        if req.organisation.is_empty() {
            return Err(Status::invalid_argument("organisation is required"));
        }
        let recipient_user_id = match req.recipient_user_id.as_str() {
            "" => None,
            id => Some(
                Uuid::parse_str(id)
                    .map_err(|_| Status::invalid_argument("recipient_user_id is a UUID"))?,
            ),
        };
        let notified_since = match req.notified_since.as_str() {
            "" => None,
            t => Some(
                chrono::DateTime::parse_from_rfc3339(t)
                    .map_err(|_| Status::invalid_argument("notified_since is RFC 3339"))?
                    .with_timezone(&chrono::Utc),
            ),
        };
        let filter = approval_notifications::Filter {
            approval_id: (!req.approval_id.is_empty()).then_some(req.approval_id),
            recipient_user_id,
            notified_since,
            limit: limit(req.limit)?,
        };

        let rows = approval_notifications::list(&self.state.db, &req.organisation, filter)
            .await
            .context("list approval notifications")
            .to_internal_error()?;
        Ok(Response::new(ListApprovalNotificationsResponse {
            notifications: rows.into_iter().map(notification_to_proto).collect(),
        }))
    }
}
