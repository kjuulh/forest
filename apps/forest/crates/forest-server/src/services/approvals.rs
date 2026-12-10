use std::collections::HashSet;

use anyhow::Context;
use chrono::{DateTime, Utc};
use mire::Command;
use serde_json::json;
use sqlx::PgConnection;
use uuid::Uuid;

pub use crate::domains::approval::Decider;
use crate::domains::approval::{
    Approval, ApprovalCommand, ApprovalEvent, ApprovalKind, ApprovalRequest, CloseReason,
    plan_stream_id, policy_stream_id,
};
use crate::services::approvers::ADMINS;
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

#[derive(Debug, Clone, PartialEq)]
enum PolicyStep {
    Request,
    Proceeded,
    Close(CloseReason),
}

fn policy_step(
    state: Option<&StageState>,
    waiting: bool,
    open: bool,
    intent_active: bool,
) -> Option<PolicyStep> {
    if waiting && intent_active {
        return (!open).then_some(PolicyStep::Request);
    }
    if !open {
        return None;
    }
    match state.map(|s| s.status) {
        Some(StageStatus::Active | StageStatus::Succeeded) => Some(PolicyStep::Proceeded),
        Some(StageStatus::Superseded) => Some(PolicyStep::Close(CloseReason::Superseded)),
        _ if !intent_active => Some(PolicyStep::Close(CloseReason::Finished)),
        Some(StageStatus::Pending) | None => None,
        _ => Some(PolicyStep::Close(CloseReason::Cancelled)),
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
        "SELECT stage_id FROM approvals
          WHERE intent_id = $1 AND status = 'open' AND kind = 'plan'",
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

    let Some(intent) = intent_facts(scope, intent_id).await? else {
        return Ok(());
    };
    let now = Utc::now();
    for (stage_id, environment, wanted) in due {
        let approvers = match (&wanted, stages.get(stage_id).map(|d| &d.config)) {
            (Wanted::Request, Some(StageConfig::Plan { approvers, .. }))
                if !open.contains(stage_id) =>
            {
                resolve_approvers(scope, &intent.organisation, approvers).await?
            }
            _ => Vec::new(),
        };
        let command = command(
            wanted,
            ApprovalKind::Plan,
            &intent,
            intent_id,
            stage_id,
            environment,
            approvers,
            now,
        );
        record(scope, &plan_stream_id(intent_id, stage_id), command).await?;
    }
    Ok(())
}

/// `waiting` holds the deploy stages this pass held back on approval
/// policies.
pub async fn sync_policy_approvals(
    scope: &mut mire::TransactionScope<'_>,
    intent_id: Uuid,
    stages: &PipelineStages,
    stage_states: &StageStates,
    waiting: &HashSet<String>,
    intent_active: bool,
) -> anyhow::Result<()> {
    let open: HashSet<String> = sqlx::query_scalar!(
        "SELECT stage_id FROM approvals
          WHERE intent_id = $1 AND status = 'open' AND kind = 'policy'",
        intent_id,
    )
    .fetch_all(&mut **scope.tx())
    .await
    .context("load open policy approvals")?
    .into_iter()
    .collect();
    if open.is_empty() && waiting.is_empty() {
        return Ok(());
    }

    let mut due: Vec<(&String, &String, Wanted)> = Vec::new();
    for (stage_id, def) in stages {
        let StageConfig::Deploy { environment } = &def.config else {
            continue;
        };
        let step = policy_step(
            stage_states.get(stage_id),
            waiting.contains(stage_id),
            open.contains(stage_id),
            intent_active,
        );
        let wanted = match step {
            None => continue,
            Some(PolicyStep::Request) => Wanted::Request,
            Some(PolicyStep::Close(reason)) => Wanted::Close(reason),
            Some(PolicyStep::Proceeded) => match approval_met(scope, intent_id, environment).await?
            {
                true => Wanted::Approve(last_approver(scope, intent_id, environment).await?),
                false => Wanted::Close(CloseReason::Waived),
            },
        };
        due.push((stage_id, environment, wanted));
    }
    if due.is_empty() {
        return Ok(());
    }
    due.sort_by(|a, b| a.0.cmp(b.0));

    let Some(intent) = intent_facts(scope, intent_id).await? else {
        return Ok(());
    };
    let now = Utc::now();
    for (stage_id, environment, wanted) in due {
        let approvers = match wanted {
            Wanted::Request => {
                let names = policy_approvers(scope, intent_id, environment).await?;
                resolve_approvers(scope, &intent.organisation, &names).await?
            }
            _ => Vec::new(),
        };
        let command = command(
            wanted,
            ApprovalKind::Policy,
            &intent,
            intent_id,
            stage_id,
            environment,
            approvers,
            now,
        );
        record(scope, &policy_stream_id(intent_id, environment), command).await?;
    }
    Ok(())
}

async fn policy_approvers(
    scope: &mut mire::TransactionScope<'_>,
    intent_id: Uuid,
    environment: &str,
) -> anyhow::Result<Vec<String>> {
    sqlx::query_scalar!(
        r#"SELECT DISTINCT a.approver AS "approver!"
           FROM policies p
           JOIN release_intents ri ON ri.project_id = p.project_id
           CROSS JOIN LATERAL jsonb_array_elements_text(
               CASE WHEN jsonb_typeof(p.config->'approvers') = 'array'
                    THEN p.config->'approvers' ELSE '[]'::jsonb END) AS a(approver)
           WHERE ri.id = $1 AND p.enabled AND p.policy_type = 'approval'
             AND p.config->>'target_environment' = $2"#,
        intent_id,
        environment,
    )
    .fetch_all(&mut **scope.tx())
    .await
    .context("load approval policy approvers")
}

/// Current members only, at the moment the wait starts: `admins` is the
/// organisation's admins then, a listed user who has left is skipped, and
/// usernames match exactly, case included.
async fn resolve_approvers(
    scope: &mut mire::TransactionScope<'_>,
    organisation: &str,
    names: &[String],
) -> anyhow::Result<Vec<Uuid>> {
    if names.is_empty() {
        return Ok(Vec::new());
    }
    let admins = names.iter().any(|n| n == ADMINS);
    sqlx::query_scalar!(
        r#"SELECT u.id
           FROM organisation_members m
           JOIN organisations o ON o.id = m.organisation_id
           JOIN users u ON u.id = m.user_id
           WHERE o.name = $1 AND (u.username = ANY($2) OR ($3 AND m.role = 'admin'))
           ORDER BY u.id"#,
        organisation,
        names,
        admins,
    )
    .fetch_all(&mut **scope.tx())
    .await
    .context("resolve approvers")
}

struct IntentFacts {
    organisation: String,
    project: String,
    slug: Option<String>,
}

async fn intent_facts(
    scope: &mut mire::TransactionScope<'_>,
    intent_id: Uuid,
) -> anyhow::Result<Option<IntentFacts>> {
    let row = sqlx::query!(
        r#"SELECT p.organisation, p.project, a.slug AS "slug?"
           FROM release_intents ri
           JOIN projects p ON p.id = ri.project_id
           LEFT JOIN annotations a ON a.id = ri.annotation_id
           WHERE ri.id = $1"#,
        intent_id,
    )
    .fetch_optional(&mut **scope.tx())
    .await
    .context("load the intent's project")?;
    if row.is_none() {
        tracing::warn!(%intent_id, "approvals not recorded: the intent's project is gone");
    }
    Ok(row.map(|r| IntentFacts {
        organisation: r.organisation,
        project: r.project,
        slug: r.slug,
    }))
}

async fn approval_met(
    scope: &mut mire::TransactionScope<'_>,
    intent_id: Uuid,
    environment: &str,
) -> anyhow::Result<bool> {
    let row = sqlx::query!(
        r#"SELECT
               (SELECT max(COALESCE((p.config->>'required_approvals')::bigint, 1))
                  FROM policies p JOIN release_intents ri ON ri.project_id = p.project_id
                 WHERE ri.id = $1 AND p.enabled AND p.policy_type = 'approval'
                   AND p.config->>'target_environment' = $2) AS required,
               (SELECT count(*) FROM approval_decisions
                 WHERE release_intent_id = $1 AND target_environment = $2
                   AND decision = 'approved') AS "approved!""#,
        intent_id,
        environment,
    )
    .fetch_one(&mut **scope.tx())
    .await
    .context("count approvals")?;
    Ok(row
        .required
        .is_some_and(|required| row.approved >= required))
}

async fn last_approver(
    scope: &mut mire::TransactionScope<'_>,
    intent_id: Uuid,
    environment: &str,
) -> anyhow::Result<Option<Decider>> {
    let row = sqlx::query!(
        "SELECT user_id, username FROM approval_decisions
          WHERE release_intent_id = $1 AND target_environment = $2 AND decision = 'approved'
          ORDER BY created_at DESC LIMIT 1",
        intent_id,
        environment,
    )
    .fetch_optional(&mut **scope.tx())
    .await
    .context("load the last approver")?;
    Ok(row.map(|r| Decider {
        username: r.username,
        user_id: Some(r.user_id),
    }))
}

fn command(
    wanted: Wanted,
    kind: ApprovalKind,
    intent: &IntentFacts,
    intent_id: Uuid,
    stage_id: &str,
    environment: &str,
    approvers: Vec<Uuid>,
    at: DateTime<Utc>,
) -> ApprovalCommand {
    match wanted {
        Wanted::Request => ApprovalCommand::Request {
            request: ApprovalRequest {
                kind,
                organisation: intent.organisation.clone(),
                project: intent.project.clone(),
                intent_id,
                stage_id: stage_id.to_string(),
                environment: environment.to_string(),
                release_slug: intent.slug.clone(),
                approvers,
            },
            at,
        },
        Wanted::Approve(by) => ApprovalCommand::Approve { by, at },
        Wanted::Reject(by) => ApprovalCommand::Reject { by, at },
        Wanted::Close(reason) => ApprovalCommand::Close { reason, at },
    }
}

async fn record(
    scope: &mut mire::TransactionScope<'_>,
    id: &str,
    command: ApprovalCommand,
) -> anyhow::Result<()> {
    let mut root = scope.load_or_default::<Approval>(id).await?;
    let events = command
        .handle(&root.state)
        .unwrap_or_else(|never| match never {});
    if events.is_empty() {
        return Ok(());
    }
    let base = root.version;
    root.record_many(events.clone());
    scope.save(&mut root).await?;
    for (offset, event) in events.iter().enumerate() {
        apply_approval(id, base + 1 + offset as i64, event, scope.tx()).await?;
        announce(id, event, scope.tx()).await?;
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
            kind,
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
                        release_slug, approvers, status, requested_at, stream_version, kind)
                   VALUES ($1, $2, $3, $4, $5, $6, $7, $8, 'open', $9, $10, $11)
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
                kind.as_str(),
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
        "SELECT organisation, project, intent_id, stage_id, environment, kind
           FROM approvals WHERE id = $1",
        id,
    )
    .fetch_one(&mut *conn)
    .await
    .context("load approval to announce")?;

    let mut metadata = json!({
        "kind": row.kind,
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
