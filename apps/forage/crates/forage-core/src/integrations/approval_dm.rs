use serde_json::json;

use super::IntegrationStore;
use super::approvals::{Approval, ApprovalHandler, ApprovalSource};
use super::baseline::DmSkip;
use super::direct::{
    DmSkipRecord, Person, RecipientDirectory, SlackDirectory, route_person, try_slack_teams,
};
use super::slack_release::{esc, is_linkable, pct};

/// The preference key for approval DMs. Forest has no preference of this type
/// yet, so every member inherits the workspace default, which is on.
pub const APPROVAL_DM_TYPE: &str = "release_awaiting_approval";

#[derive(Debug, Clone, PartialEq)]
pub struct Delivery {
    pub recipient_user_id: String,
    pub slack_team_id: String,
    pub slack_channel: String,
    pub slack_ts: String,
}

/// Forest's record of approval DMs (`ApprovalService`).
#[async_trait::async_trait]
pub trait ApprovalDeliveries: Send + Sync {
    async fn delivered(
        &self,
        organisation: &str,
        approval_id: &str,
    ) -> Result<Vec<Delivery>, String>;
    /// Returns the delivery Forest keeps, which is an earlier one when
    /// another writer recorded first.
    async fn record(
        &self,
        organisation: &str,
        approval_id: &str,
        delivery: &Delivery,
    ) -> Result<Delivery, String>;
}

#[derive(Debug, Clone, PartialEq)]
pub struct DmMessage {
    pub text: String,
    pub blocks: Vec<serde_json::Value>,
}

/// Errors are Slack's or the transport's, as `slack <method>: <error>`.
#[async_trait::async_trait]
pub trait SlackMessenger: Send + Sync {
    /// Returns the DM's channel and ts.
    async fn post(
        &self,
        access_token: &str,
        slack_user_id: &str,
        message: &DmMessage,
    ) -> Result<(String, String), String>;
    async fn update(
        &self,
        access_token: &str,
        channel: &str,
        ts: &str,
        message: &DmMessage,
    ) -> Result<(), String>;
    async fn delete(&self, access_token: &str, channel: &str, ts: &str) -> Result<(), String>;
}

/// Only Forest failing for every workspace is worth a retry. A Slack
/// directory error can be permanent (a revoked token, a missing scope), and
/// retrying it would hold back the organisation's approval stream.
fn forest_was_down(skips: &[DmSkipRecord]) -> bool {
    !skips.is_empty() && skips.iter().all(|s| s.reason == DmSkip::ForestUnavailable)
}

/// A failure that may pass on its own. Anything else would fail the same way
/// on every retry, and retrying it would hold back the organisation's later
/// approval events.
fn retryable(error: &str) -> bool {
    [
        "ratelimited",
        " http",
        "timed out",
        "internal_error",
        "fatal_error",
        "service_unavailable",
        "request_timeout",
    ]
    .iter()
    .any(|e| error.contains(e))
}

/// Long enough to ride out a forest-server restart's dropped connections.
const RECORD_RETRY_DELAY: std::time::Duration = std::time::Duration::from_millis(500);

pub struct ApprovalDms<'a> {
    pub store: &'a dyn IntegrationStore,
    pub recipients: Option<&'a dyn RecipientDirectory>,
    pub directory: Option<&'a dyn SlackDirectory>,
    pub deliveries: &'a dyn ApprovalDeliveries,
    pub approvals: &'a dyn ApprovalSource,
    pub slack: &'a dyn SlackMessenger,
    pub forage_url: &'a str,
}

#[async_trait::async_trait]
impl ApprovalHandler for ApprovalDms<'_> {
    /// One DM per approval and author, through the first workspace that can
    /// reach them: Forest keeps one delivery per recipient.
    async fn requested(&self, approval: &Approval) -> Result<(), String> {
        let org = approval.organisation.as_str();
        let Ok(author) = uuid::Uuid::parse_str(&approval.author_user_id).map(|u| u.to_string())
        else {
            tracing::warn!(org, approval = %approval.id, author = %approval.author_user_id, "approval author is not a user id; not DMed");
            return Ok(());
        };
        let author = author.as_str();
        let delivered = self.deliveries.delivered(org, &approval.id).await?;
        if delivered.iter().any(|d| d.recipient_user_id == author) {
            return Ok(());
        }
        try_slack_teams(self.store, org).await?;

        let person = Person {
            organisation: org,
            user_id: author,
            username: "",
            attribution: &approval.author_attribution,
        };
        let routed = route_person(
            self.store,
            self.recipients,
            self.directory,
            &person,
            APPROVAL_DM_TYPE,
            false,
            chrono::Utc::now(),
        )
        .await;
        for s in &routed.skips {
            tracing::info!(org, approval = %approval.id, user_id = %s.user_id, reason = %s.reason.describe(), "approval DM skipped");
        }
        let Some(target) = routed.targets.into_iter().next() else {
            let forest_down = forest_was_down(&routed.skips);
            return match forest_down {
                true => Err("routing the approval DM: Forest unavailable".into()),
                false => Ok(()),
            };
        };

        let message = render(approval, self.forage_url);
        let (channel, ts) = match self
            .slack
            .post(&target.access_token, &target.slack_user_id, &message)
            .await
        {
            Ok(posted) => posted,
            Err(e) if retryable(&e) => return Err(e),
            Err(e) => {
                tracing::warn!(org, approval = %approval.id, error = %e, "approval DM failed; not retrying");
                return Ok(());
            }
        };
        let ours = Delivery {
            recipient_user_id: author.to_string(),
            slack_team_id: target.team_id,
            slack_channel: channel,
            slack_ts: ts,
        };
        match self.keep(org, &approval.id, &ours).await {
            Kept::Ours => {
                tracing::info!(org, approval = %approval.id, user_id = author, "approval DM sent");
                self.edit_if_resolved(approval, &target.access_token, &ours)
                    .await;
                Ok(())
            }
            Kept::Other => {
                self.take_back(&target.access_token, &ours).await;
                Ok(())
            }
            Kept::Unknown(e) => {
                self.take_back(&target.access_token, &ours).await;
                Err(e)
            }
        }
    }

    async fn resolved(&self, approval: &Approval) -> Result<(), String> {
        let org = approval.organisation.as_str();
        let delivered = self.deliveries.delivered(org, &approval.id).await?;
        if delivered.is_empty() {
            return Ok(());
        }
        let teams = try_slack_teams(self.store, org).await?;
        let message = render(approval, self.forage_url);
        for d in delivered {
            let Some(team) = teams.iter().find(|t| t.team_id == d.slack_team_id) else {
                tracing::warn!(org, approval = %approval.id, team_id = %d.slack_team_id, "approval DM's workspace is no longer connected; not edited");
                continue;
            };
            match self
                .slack
                .update(&team.access_token, &d.slack_channel, &d.slack_ts, &message)
                .await
            {
                Ok(()) => {}
                Err(e) if retryable(&e) => return Err(e),
                Err(e) => {
                    tracing::warn!(org, approval = %approval.id, error = %e, "approval DM not edited; not retrying")
                }
            }
        }
        Ok(())
    }
}

enum Kept {
    Ours,
    Other,
    Unknown(String),
}

impl ApprovalDms<'_> {
    /// Which delivery Forest keeps. Recording is idempotent, so a failed call
    /// is tried again, and a call whose response was lost is recognised by
    /// reading the deliveries back, before anything is deleted.
    async fn keep(&self, org: &str, approval_id: &str, ours: &Delivery) -> Kept {
        let mut last = String::new();
        for attempt in 0..2 {
            if attempt > 0 {
                tokio::time::sleep(RECORD_RETRY_DELAY).await;
            }
            match self.deliveries.record(org, approval_id, ours).await {
                Ok(kept) if &kept == ours => return Kept::Ours,
                Ok(_) => return Kept::Other,
                Err(e) => last = e,
            }
        }
        tokio::time::sleep(RECORD_RETRY_DELAY).await;
        match self.deliveries.delivered(org, approval_id).await {
            Ok(all) => match all
                .iter()
                .find(|d| d.recipient_user_id == ours.recipient_user_id)
            {
                Some(kept) if kept == ours => Kept::Ours,
                Some(_) => Kept::Other,
                None => Kept::Unknown(last),
            },
            Err(_) => Kept::Unknown(last),
        }
    }

    /// A resolution handled while the DM was being sent found nothing to
    /// edit, so the DM is brought up to date here.
    async fn edit_if_resolved(&self, approval: &Approval, access_token: &str, d: &Delivery) {
        let current = match self
            .approvals
            .get_approval(&approval.organisation, &approval.id)
            .await
        {
            Ok(Some(a)) if a.status != "open" => a,
            Ok(_) => return,
            Err(e) => {
                tracing::warn!(approval = %approval.id, error = %e, "could not re-read the approval after its DM");
                return;
            }
        };
        let message = render(&current, self.forage_url);
        if let Err(e) = self
            .slack
            .update(access_token, &d.slack_channel, &d.slack_ts, &message)
            .await
        {
            tracing::warn!(approval = %approval.id, error = %e, "approval DM not brought up to date");
        }
    }

    /// Removes a DM Forest does not keep, so the author sees exactly one.
    async fn take_back(&self, access_token: &str, d: &Delivery) {
        if let Err(e) = self
            .slack
            .delete(access_token, &d.slack_channel, &d.slack_ts)
            .await
        {
            tracing::warn!(channel = %d.slack_channel, error = %e, "duplicate approval DM could not be deleted");
        }
    }
}

pub fn render(approval: &Approval, forage_url: &str) -> DmMessage {
    let by = |verb: &str| match approval.resolved_by.as_str() {
        "" => verb.to_string(),
        who => format!("{verb} by {}", esc(who)),
    };
    let (emoji, headline) = match approval.status.as_str() {
        "open" => (":hourglass_flowing_sand:", "Approval needed".to_string()),
        "approved" => (":white_check_mark:", by("Approved")),
        "rejected" => (":x:", by("Rejected")),
        _ => (
            ":heavy_minus_sign:",
            match approval.close_reason.as_str() {
                "superseded" => "Superseded by a newer release",
                "stale" => "Stale: a newer plan exists",
                "cancelled" => "Cancelled",
                "finished" => "Release ended before approval",
                "waived" => "No longer needs approval",
                _ => "Closed",
            }
            .to_string(),
        ),
    };
    let what = match approval.kind.as_str() {
        "policy" => "Deploy",
        _ => "Plan",
    };
    let subject = format!(
        "{what} to *{}* in *{}*",
        esc(&approval.environment),
        esc(&approval.project)
    );
    let url = release_url(approval, forage_url);
    let release = match (url.is_empty(), approval.release_slug.is_empty()) {
        (_, true) => String::new(),
        (true, false) => format!(" · {}", esc(&approval.release_slug)),
        (false, false) => format!(" · <{url}|{}>", esc(&approval.release_slug)),
    };
    let mut blocks = vec![json!({
        "type": "section",
        "text": { "type": "mrkdwn", "text": format!("{emoji} *{headline}*\n{subject}{release}") },
    })];
    if approval.status == "open" && !url.is_empty() {
        blocks.push(json!({
            "type": "actions",
            "elements": [{
                "type": "button",
                "text": { "type": "plain_text", "text": "Review" },
                "url": url,
            }],
        }));
    }
    DmMessage {
        text: format!(
            "{headline}: {what} to {} in {}",
            esc(&approval.environment),
            esc(&approval.project)
        ),
        blocks,
    }
}

fn release_url(approval: &Approval, forage_url: &str) -> String {
    let base = forage_url.trim_end_matches('/');
    if base.is_empty() || approval.release_slug.is_empty() {
        return String::new();
    }
    let url = format!(
        "{base}/orgs/{}/projects/{}/releases/{}",
        pct(&approval.organisation),
        pct(&approval.project),
        pct(&approval.release_slug)
    );
    if is_linkable(&url) {
        url
    } else {
        String::new()
    }
}

#[cfg(test)]
#[path = "approval_dm_tests.rs"]
mod tests;
