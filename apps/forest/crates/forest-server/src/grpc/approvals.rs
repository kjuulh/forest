use anyhow::Context;
use forest_grpc_interface::{approval_service_server::ApprovalService, *};
use tonic::{Request, Response, Status};
use uuid::Uuid;

use crate::{
    grpc::{artifacts::GrpcErrorExt, authorize},
    state::State,
};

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
}

fn to_proto(r: Row) -> forest_grpc_interface::Approval {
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
            r#"SELECT id, organisation, project, kind, intent_id, stage_id, environment,
                      release_slug, approvers, status, close_reason, resolved_by,
                      resolved_by_user_id, requested_at, resolved_at
               FROM approvals WHERE organisation = $1 AND id = $2"#,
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
        let limit = match req.limit {
            0 => 50,
            n if n < 0 => return Err(Status::invalid_argument("limit cannot be negative")),
            n => i64::from(n.min(200)),
        };
        let intents = req
            .release_intent_ids
            .iter()
            .map(|id| Uuid::parse_str(id))
            .collect::<Result<Vec<_>, _>>()
            .map_err(|_| Status::invalid_argument("release_intent_ids are UUIDs"))?;

        let rows = sqlx::query_as!(
            Row,
            r#"SELECT id, organisation, project, kind, intent_id, stage_id, environment,
                      release_slug, approvers, status, close_reason, resolved_by,
                      resolved_by_user_id, requested_at, resolved_at
               FROM approvals
               WHERE organisation = $1
                 AND ($2::text IS NULL OR project = $2)
                 AND (NOT $3 OR status = 'open')
                 AND ($4::uuid IS NULL OR $4 = ANY(approvers))
                 AND (cardinality($6::uuid[]) = 0 OR intent_id = ANY($6))
               ORDER BY requested_at DESC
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
}
