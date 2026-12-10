use std::collections::HashSet;

use chrono::{DateTime, Utc};

use super::baseline::MAX_DM_EVENT_AGE_SECS;

pub const APPROVAL_SUBSCRIPTION: &str = "forage-approvals";
pub const APPROVAL_RESOURCE_TYPE: &str = "approval";

/// Forest's approval as Forage needs it; timestamps stay RFC 3339 strings as
/// Forest sends them.
#[derive(Debug, Clone, PartialEq)]
pub struct Approval {
    pub id: String,
    pub organisation: String,
    pub project: String,
    pub kind: String,
    pub release_intent_id: String,
    pub stage_id: String,
    pub environment: String,
    pub release_slug: String,
    pub status: String,
    pub close_reason: String,
    pub resolved_by: String,
    pub requested_at: String,
    pub author_user_id: String,
    pub author_attribution: String,
}

#[async_trait::async_trait]
pub trait ApprovalSource: Send + Sync {
    /// `Ok(None)` when `organisation` has no approval `id`. An `Err` means
    /// Forest could not answer, and the event is retried.
    async fn get_approval(&self, organisation: &str, id: &str) -> Result<Option<Approval>, String>;
}

/// What happens to an approval that passed [`triage`]. An `Err` leaves the
/// event unacknowledged, which holds back every later approval event of the
/// organisation until it succeeds, so return one only for a failure a retry
/// can fix. A handler must tolerate seeing an event twice.
#[async_trait::async_trait]
pub trait ApprovalHandler: Send + Sync {
    async fn requested(&self, approval: &Approval) -> Result<(), String>;
    async fn resolved(&self, approval: &Approval) -> Result<(), String>;
}

#[derive(Debug, Clone, PartialEq)]
pub enum Triage {
    Requested(Approval),
    Resolved(Approval),
    Skipped(Skip),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Skip {
    NotAnApproval,
    Gone,
    NoLongerOpen,
    Stale,
    NotAllowed,
}

/// Decides what an org event means for approval DMs. A request is only worth
/// a DM while it is open and fresh: the subscription can be behind, and the
/// approvals requested when Forest first recorded them all look new. Only an
/// author in `allowed` is ever told.
pub async fn triage(
    source: &dyn ApprovalSource,
    allowed: &HashSet<String>,
    organisation: &str,
    resource_type: &str,
    action: &str,
    resource_id: &str,
    now: DateTime<Utc>,
) -> Result<Triage, String> {
    if resource_type != APPROVAL_RESOURCE_TYPE
        || !matches!(action, "requested" | "approved" | "rejected" | "closed")
    {
        return Ok(Triage::Skipped(Skip::NotAnApproval));
    }
    let Some(approval) = source.get_approval(organisation, resource_id).await? else {
        return Ok(Triage::Skipped(Skip::Gone));
    };
    if action != "requested" {
        return Ok(Triage::Resolved(approval));
    }
    if approval.status != "open" {
        return Ok(Triage::Skipped(Skip::NoLongerOpen));
    }
    let fresh = DateTime::parse_from_rfc3339(&approval.requested_at)
        .is_ok_and(|t| (now - t.with_timezone(&Utc)).num_seconds() <= MAX_DM_EVENT_AGE_SECS);
    if !fresh {
        return Ok(Triage::Skipped(Skip::Stale));
    }
    if !allowed.contains(&approval.author_user_id.to_ascii_lowercase()) {
        return Ok(Triage::Skipped(Skip::NotAllowed));
    }
    Ok(Triage::Requested(approval))
}

#[cfg(test)]
#[path = "approvals_tests.rs"]
mod tests;
