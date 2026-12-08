use std::collections::HashSet;

use anyhow::Context;
use chrono::Utc;
use mire::Command;
use serde_json::json;
use sqlx::PgConnection;
use uuid::Uuid;

pub use crate::domains::approval::Decider;
use crate::domains::approval::{
    Approval, ApprovalCommand, ApprovalEvent, ApprovalRequest, CloseReason, plan_stream_id,
};
use crate::services::release_pipeline::{
    ApprovalStatus, PipelineStages, StageConfig, StageState, StageStates, StageStatus,
};

pub const ORG_EVENT_RESOURCE_TYPE: &str = "approval";

#[derive(Debug, Clone, PartialEq)]
enum Wanted {
    Request,
    Approve(Option<Decider>),
    Reject(Option<Decider>),
    Close(CloseReason),
}

fn wanted(state: Option<&StageState>, intent_active: bool, actor: Option<&Decider>) -> Wanted {
    let ended = if intent_active {
        CloseReason::Cancelled
    } else {
        CloseReason::Finished
    };
    let Some(state) = state else {
        return Wanted::Close(ended);
    };
    let by = || {
        actor.cloned().or_else(|| {
            state.approved_by.clone().map(|username| Decider {
                username,
                user_id: None,
            })
        })
    };
    match state.approval_status {
        Some(ApprovalStatus::Approved) => Wanted::Approve(by()),
        Some(ApprovalStatus::Rejected) => Wanted::Reject(by()),
        Some(ApprovalStatus::AwaitingApproval) if state.stale_by.is_some() => {
            Wanted::Close(CloseReason::Stale)
        }
        Some(ApprovalStatus::AwaitingApproval)
            if intent_active && state.status == StageStatus::Active =>
        {
            Wanted::Request
        }
        _ if state.status == StageStatus::Superseded => Wanted::Close(CloseReason::Superseded),
        _ => Wanted::Close(ended),
    }
}

/// `actor` is who approved or rejected in this transaction, if anyone did.
pub async fn sync_plan_approvals(
    scope: &mut mire::TransactionScope<'_>,
    intent_id: Uuid,
    stages: &PipelineStages,
    stage_states: &StageStates,
    intent_active: bool,
    actor: Option<&Decider>,
) -> anyhow::Result<()> {
    let open: HashSet<String> = sqlx::query_scalar!(
        "SELECT stage_id FROM approvals WHERE intent_id = $1 AND status = 'open'",
        intent_id,
    )
    .fetch_all(&mut **scope.tx())
    .await
    .context("load open approvals")?
    .into_iter()
    .collect();

    let mut due: Vec<(&String, &String, Wanted)> = stages
        .iter()
        .filter_map(|(stage_id, def)| match &def.config {
            StageConfig::Plan { environment, .. } => Some((stage_id, environment)),
            _ => None,
        })
        .filter_map(|(stage_id, environment)| {
            let wanted = wanted(stage_states.get(stage_id), intent_active, actor);
            (open.contains(stage_id) || wanted == Wanted::Request).then_some((
                stage_id,
                environment,
                wanted,
            ))
        })
        .collect();
    if due.is_empty() {
        return Ok(());
    }
    due.sort_by(|a, b| a.0.cmp(b.0));

    let Some(intent) = sqlx::query!(
        r#"SELECT p.organisation, p.project, a.slug AS "slug?"
           FROM release_intents ri
           JOIN projects p ON p.id = ri.project_id
           LEFT JOIN annotations a ON a.id = ri.annotation_id
           WHERE ri.id = $1"#,
        intent_id,
    )
    .fetch_optional(&mut **scope.tx())
    .await
    .context("load the intent's project")?
    else {
        tracing::warn!(%intent_id, "approvals not recorded: the intent's project is gone");
        return Ok(());
    };

    let now = Utc::now();
    for (stage_id, environment, wanted) in due {
        let command = match wanted {
            Wanted::Request => ApprovalCommand::Request {
                request: ApprovalRequest {
                    organisation: intent.organisation.clone(),
                    project: intent.project.clone(),
                    intent_id,
                    stage_id: stage_id.clone(),
                    environment: environment.clone(),
                    release_slug: intent.slug.clone(),
                    approvers: Vec::new(),
                },
                at: now,
            },
            Wanted::Approve(by) => ApprovalCommand::Approve { by, at: now },
            Wanted::Reject(by) => ApprovalCommand::Reject { by, at: now },
            Wanted::Close(reason) => ApprovalCommand::Close { reason, at: now },
        };

        let id = plan_stream_id(intent_id, stage_id);
        let mut root = scope.load_or_default::<Approval>(&id).await?;
        let events = command
            .handle(&root.state)
            .unwrap_or_else(|never| match never {});
        if events.is_empty() {
            continue;
        }
        let base = root.version;
        root.record_many(events.clone());
        scope.save(&mut root).await?;
        for (offset, event) in events.iter().enumerate() {
            apply_approval(&id, base + 1 + offset as i64, event, scope.tx()).await?;
            announce(&id, event, scope.tx()).await?;
        }
    }
    Ok(())
}

/// Projection only. A rebuild that replays the streams through it announces
/// nothing; announcements are written once, when an event is first saved.
pub async fn apply_approval(
    id: &str,
    stream_version: i64,
    event: &ApprovalEvent,
    conn: &mut PgConnection,
) -> anyhow::Result<()> {
    match event {
        ApprovalEvent::Requested {
            organisation,
            project,
            intent_id,
            stage_id,
            environment,
            release_slug,
            approvers,
            requested_at,
        } => {
            sqlx::query!(
                r#"INSERT INTO approvals
                       (id, organisation, project, intent_id, stage_id, environment,
                        release_slug, approvers, status, requested_at, stream_version)
                   VALUES ($1, $2, $3, $4, $5, $6, $7, $8, 'open', $9, $10)
                   ON CONFLICT (id) DO UPDATE SET
                       status = EXCLUDED.status,
                       approvers = EXCLUDED.approvers,
                       stream_version = EXCLUDED.stream_version
                   WHERE approvals.stream_version < EXCLUDED.stream_version"#,
                id,
                organisation,
                project,
                intent_id,
                stage_id,
                environment,
                release_slug.as_deref(),
                approvers,
                requested_at,
                stream_version,
            )
            .execute(&mut *conn)
            .await
            .context("project approval request")?;
        }
        ApprovalEvent::Approved { by, by_user_id, at }
        | ApprovalEvent::Rejected { by, by_user_id, at } => {
            let status = match event {
                ApprovalEvent::Approved { .. } => "approved",
                _ => "rejected",
            };
            sqlx::query!(
                r#"UPDATE approvals
                   SET status = $3, resolved_by = $4, resolved_by_user_id = $5,
                       resolved_at = $6, stream_version = $2
                   WHERE id = $1 AND stream_version < $2"#,
                id,
                stream_version,
                status,
                by.as_deref(),
                *by_user_id,
                at,
            )
            .execute(&mut *conn)
            .await
            .context("project approval decision")?;
        }
        ApprovalEvent::Closed { reason, at } => {
            sqlx::query!(
                r#"UPDATE approvals
                   SET status = 'closed', close_reason = $3, resolved_at = $4,
                       stream_version = $2
                   WHERE id = $1 AND stream_version < $2"#,
                id,
                stream_version,
                reason.as_str(),
                at,
            )
            .execute(&mut *conn)
            .await
            .context("project approval close")?;
        }
    }
    Ok(())
}

async fn announce(id: &str, event: &ApprovalEvent, conn: &mut PgConnection) -> anyhow::Result<()> {
    let row = sqlx::query!(
        "SELECT organisation, project, intent_id, stage_id, environment FROM approvals WHERE id = $1",
        id,
    )
    .fetch_one(&mut *conn)
    .await
    .context("load approval to announce")?;

    let mut metadata = json!({
        "intent_id": row.intent_id.to_string(),
        "stage_id": row.stage_id,
        "environment": row.environment,
    });
    let action = match event {
        ApprovalEvent::Requested { .. } => "requested",
        ApprovalEvent::Approved { by, .. } | ApprovalEvent::Rejected { by, .. } => {
            if let Some(by) = by {
                metadata["by"] = json!(by);
            }
            if matches!(event, ApprovalEvent::Approved { .. }) {
                "approved"
            } else {
                "rejected"
            }
        }
        ApprovalEvent::Closed { reason, .. } => {
            metadata["reason"] = json!(reason.as_str());
            "closed"
        }
    };
    sqlx::query!(
        r#"INSERT INTO org_events (organisation, project, resource_type, action, resource_id, metadata)
           VALUES ($1, $2, $3, $4, $5, $6)"#,
        row.organisation,
        row.project,
        ORG_EVENT_RESOURCE_TYPE,
        action,
        id,
        metadata,
    )
    .execute(&mut *conn)
    .await
    .context("announce approval")?;
    Ok(())
}

#[cfg(test)]
#[path = "approvals_tests.rs"]
mod tests;
