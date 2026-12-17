use std::collections::HashMap;

use chrono::{DateTime, Utc};
use forest_domain::approvals::notifications::RecordNotification;
use forest_grpc_interface::{
    Approval, ApprovalNotification, ListApprovalNotificationsRequest, ListApprovalsRequest,
    RecordApprovalNotificationRequest,
};
use forest_persistence::repositories::{
    approval_notifications::{self, Notification},
    approvals::{self, ApprovalRow},
};
use tonic::Status;
use uuid::Uuid;

const MAX_SLACK_REF: usize = 64;

pub type ResolveAuthor =
    fn(&HashMap<String, String>, Option<&str>, Option<&str>) -> (Option<String>, Option<String>);

pub fn approval_not_found() -> Status {
    Status::not_found("approval not found")
}

pub fn approval(r: ApprovalRow, resolve_author: ResolveAuthor) -> Approval {
    let metadata: HashMap<String, String> = r
        .annotation_metadata
        .and_then(|m| serde_json::from_value(m).ok())
        .unwrap_or_default();
    let (source, actor) = (r.source_user_id.as_deref(), r.actor_type.as_deref());
    let (author_user_id, author_attribution) = resolve_author(&metadata, source, actor);
    Approval {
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
        author_user_id: author_user_id.unwrap_or_default(),
        author_attribution: author_attribution.unwrap_or_default(),
    }
}

pub fn notification(n: Notification) -> ApprovalNotification {
    ApprovalNotification {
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

pub fn approval_filter(req: ListApprovalsRequest) -> Result<(String, approvals::Filter), Status> {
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
    Ok((
        req.organisation,
        approvals::Filter {
            project,
            open_only: req.open_only,
            approver,
            limit,
            intents,
        },
    ))
}

pub fn record_notification(
    req: RecordApprovalNotificationRequest,
    now: impl FnOnce() -> DateTime<Utc>,
) -> Result<RecordNotification, Status> {
    if req.organisation.is_empty() || req.approval_id.is_empty() {
        return Err(Status::invalid_argument(
            "organisation and approval_id are required",
        ));
    }
    let recipient_user_id = Uuid::parse_str(&req.recipient_user_id)
        .map_err(|_| Status::invalid_argument("recipient_user_id is a UUID"))?;
    Ok(RecordNotification {
        organisation: req.organisation,
        approval_id: req.approval_id,
        recipient_user_id,
        slack_team_id: slack_ref("slack_team_id", req.slack_team_id)?,
        slack_channel: slack_ref("slack_channel", req.slack_channel)?,
        slack_ts: slack_ref("slack_ts", req.slack_ts)?,
        at: now(),
    })
}

pub fn notification_filter(
    req: ListApprovalNotificationsRequest,
) -> Result<(String, approval_notifications::Filter), Status> {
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
    Ok((req.organisation, filter))
}
