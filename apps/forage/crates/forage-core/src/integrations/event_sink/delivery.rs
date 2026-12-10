use std::sync::Mutex;
use std::time::Duration;

use mire::{Aggregate, Command};

use chrono::{DateTime, Utc};
use serde_json::Value;

use super::IntegrationEventRecord;
use super::delivery_domain::{
    AttemptResult, DeliveryCommand, DeliveryCommandError, DeliveryEvent, DeliveryState,
    delivery_id, test_delivery_id,
};
use crate::integrations::IntegrationError;

pub const MAX_ERROR_CHARS: usize = 500;
const BASE_BACKOFF: Duration = Duration::from_secs(30);
const MAX_BACKOFF: Duration = Duration::from_secs(30 * 60);
const RETRY_WINDOW: chrono::Duration = chrono::Duration::hours(24);
/// Claims without a recorded outcome (a worker that crashes or hangs on the
/// row) are bounded: past this the delivery fails instead of looping forever.
pub const MAX_CLAIMS: i32 = 100;
pub const DEFAULT_RETENTION: Duration = Duration::from_secs(30 * 24 * 60 * 60);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EventDeliveryStatus {
    Pending,
    Retrying,
    Delivered,
    Failed,
    Skipped,
}

impl EventDeliveryStatus {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Pending => "pending",
            Self::Retrying => "retrying",
            Self::Delivered => "delivered",
            Self::Failed => "failed",
            Self::Skipped => "skipped",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "pending" => Some(Self::Pending),
            "retrying" => Some(Self::Retrying),
            "delivered" => Some(Self::Delivered),
            "failed" => Some(Self::Failed),
            "skipped" => Some(Self::Skipped),
            _ => None,
        }
    }

    pub fn is_due_state(&self) -> bool {
        matches!(self, Self::Pending | Self::Retrying)
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct EventDelivery {
    pub id: String,
    pub integration_id: String,
    pub organisation: String,
    pub event_id: String,
    pub event_type: String,
    pub event_payload: Value,
    pub status: EventDeliveryStatus,
    pub attempts: i32,
    pub next_attempt_at: DateTime<Utc>,
    pub first_attempt_at: Option<DateTime<Utc>>,
    pub last_status_code: Option<i32>,
    pub last_error: Option<String>,
    pub is_test: bool,
    pub created_at: DateTime<Utc>,
    pub delivered_at: Option<DateTime<Utc>>,
}

#[derive(Debug, Clone, PartialEq)]
pub enum AttemptOutcome {
    Delivered {
        status: u16,
    },
    Retry {
        status: Option<u16>,
        error: String,
        retry_after: Option<Duration>,
    },
    Failed {
        status: Option<u16>,
        error: String,
    },
    Skipped,
}

pub fn classify_response(status: u16, retry_after: Option<&str>) -> AttemptOutcome {
    match status {
        200..=299 => AttemptOutcome::Delivered { status },
        408 | 429 | 500..=599 => AttemptOutcome::Retry {
            status: Some(status),
            error: format!("sink answered {status}"),
            retry_after: retry_after
                .and_then(|v| v.trim().parse::<u64>().ok())
                .map(Duration::from_secs),
        },
        _ => AttemptOutcome::Failed {
            status: Some(status),
            error: format!("sink answered {status}"),
        },
    }
}

pub fn classify_transport_error(error: &str) -> AttemptOutcome {
    AttemptOutcome::Retry {
        status: None,
        error: truncate_error(error),
        retry_after: None,
    }
}

/// `jitter` is in `[0, 1]` and stretches the delay by up to a quarter; the
/// result never exceeds the 30 minute cap.
pub fn backoff(attempt: u32, jitter: f64) -> Duration {
    let exp = attempt.saturating_sub(1).min(16);
    let base = BASE_BACKOFF.saturating_mul(1u32 << exp).min(MAX_BACKOFF);
    base.mul_f64(1.0 + jitter.clamp(0.0, 1.0) * 0.25)
        .min(MAX_BACKOFF)
}

pub fn truncate_error(error: &str) -> String {
    error.chars().take(MAX_ERROR_CHARS).collect()
}

/// Decides what an attempt's outcome means for the delivery: retry with
/// backoff inside the 24 hour window, or a terminal result.
pub fn attempt_result(
    first_attempt_at: DateTime<Utc>,
    attempt: i32,
    outcome: &AttemptOutcome,
    now: DateTime<Utc>,
    jitter: f64,
) -> AttemptResult {
    let code = |s: &Option<u16>| s.map(i32::from);
    match outcome {
        AttemptOutcome::Delivered { status } => AttemptResult::Delivered {
            status_code: i32::from(*status),
        },
        AttemptOutcome::Skipped => AttemptResult::Skipped,
        AttemptOutcome::Failed { status, error } => AttemptResult::Failed {
            status_code: code(status),
            reason: truncate_error(error),
        },
        AttemptOutcome::Retry {
            status,
            error,
            retry_after,
        } => {
            if now - first_attempt_at >= RETRY_WINDOW {
                return AttemptResult::Failed {
                    status_code: code(status),
                    reason: truncate_error(&format!("gave up after 24h of retries: {error}")),
                };
            }
            let delay = retry_after
                .map(|d| d.min(MAX_BACKOFF))
                .unwrap_or_else(|| backoff(attempt.max(1) as u32, jitter));
            AttemptResult::Retry {
                status_code: code(status),
                error: truncate_error(error),
                next_attempt_at: now
                    + chrono::Duration::from_std(delay).unwrap_or(chrono::Duration::zero()),
            }
        }
    }
}

impl EventDelivery {
    pub fn from_state(state: &DeliveryState) -> Option<Self> {
        let status = state.status()?;
        let created_at = state.created_at?;
        Some(EventDelivery {
            id: state.delivery_id.clone(),
            integration_id: state.integration_id.clone(),
            organisation: state.organisation.clone(),
            event_id: state.event_id.clone(),
            event_type: state.event_type.clone(),
            event_payload: state.payload.clone(),
            status,
            attempts: state.attempts,
            next_attempt_at: state.next_attempt_at.unwrap_or(created_at),
            first_attempt_at: state.first_attempt_at,
            last_status_code: state.last_status_code,
            last_error: state.last_error.clone(),
            is_test: state.is_test,
            created_at,
            delivered_at: state.delivered_at,
        })
    }
}

/// A delivery a worker holds until `lease_token` is replaced by a later claim
/// or the lease expires. `attempt` counts claims, so it rises even when a
/// worker dies before recording an outcome.
#[derive(Debug, Clone, PartialEq)]
pub struct ClaimedDelivery {
    pub delivery: EventDelivery,
    pub lease_token: String,
    pub attempt: i32,
}

#[async_trait::async_trait]
pub trait EventDeliveryStore: Send + Sync {
    /// One delivery per integration; an event already enqueued for an
    /// integration records nothing. Returns the number newly enqueued.
    async fn enqueue(
        &self,
        event: &IntegrationEventRecord,
        integration_ids: &[String],
    ) -> Result<usize, IntegrationError>;

    async fn enqueue_test(
        &self,
        integration_id: &str,
        event: &IntegrationEventRecord,
    ) -> Result<String, IntegrationError>;

    /// Due deliveries not leased by another worker, each with a fresh lease.
    async fn claim_due(
        &self,
        limit: usize,
        lease: Duration,
    ) -> Result<Vec<ClaimedDelivery>, IntegrationError>;

    /// Records the outcome of a claimed attempt. Returns false, recording
    /// nothing, when the claim's lease was taken over by another worker.
    async fn record_attempt(
        &self,
        claim: &ClaimedDelivery,
        result: AttemptResult,
        at: DateTime<Utc>,
    ) -> Result<bool, IntegrationError>;

    async fn list_deliveries(
        &self,
        integration_id: &str,
        limit: usize,
    ) -> Result<Vec<EventDelivery>, IntegrationError>;

    /// Only failed or skipped deliveries of that integration can be resent.
    async fn resend(
        &self,
        integration_id: &str,
        id: &str,
        by: &str,
    ) -> Result<(), IntegrationError>;

    /// Drops terminal deliveries last changed before `older_than` ago from the
    /// read model. Returns how many were pruned.
    async fn prune_terminal(&self, older_than: Duration) -> Result<usize, IntegrationError>;
}

pub fn command_error(e: DeliveryCommandError, id: &str) -> IntegrationError {
    match e {
        DeliveryCommandError::NotFound => IntegrationError::NotFound(id.to_string()),
        e => IntegrationError::InvalidInput(e.to_string()),
    }
}

pub fn enqueue_command(
    delivery_id: String,
    integration_id: &str,
    event: &IntegrationEventRecord,
    is_test: bool,
    at: DateTime<Utc>,
) -> DeliveryCommand {
    DeliveryCommand::Enqueue {
        delivery_id,
        organisation: event.organisation.clone(),
        integration_id: integration_id.to_string(),
        event_id: event.id.clone(),
        event_type: event.event_type.clone(),
        payload: event.payload.clone(),
        is_test,
        at,
    }
}

struct MemoryRow {
    state: DeliveryState,
    claims: i32,
    lease_token: Option<String>,
    leased_until: Option<DateTime<Utc>>,
}

/// The same commands and fencing as the Postgres store, without a database.
#[derive(Default)]
pub struct InMemoryEventDeliveryStore {
    rows: Mutex<Vec<MemoryRow>>,
}

impl InMemoryEventDeliveryStore {
    pub fn new() -> Self {
        Self::default()
    }
}

fn store_err<T>(_: T) -> IntegrationError {
    IntegrationError::Store("delivery store lock poisoned".into())
}

fn apply_command(
    state: &mut DeliveryState,
    cmd: DeliveryCommand,
) -> Result<Vec<DeliveryEvent>, DeliveryCommandError> {
    let events = cmd.handle(state)?;
    for e in &events {
        state.apply(e);
    }
    Ok(events)
}

#[async_trait::async_trait]
impl EventDeliveryStore for InMemoryEventDeliveryStore {
    async fn enqueue(
        &self,
        event: &IntegrationEventRecord,
        integration_ids: &[String],
    ) -> Result<usize, IntegrationError> {
        let mut rows = self.rows.lock().map_err(store_err)?;
        let mut inserted = 0;
        for integration_id in integration_ids {
            let id = delivery_id(integration_id, &event.id);
            if rows.iter().any(|r| r.state.delivery_id == id) {
                continue;
            }
            let mut state = DeliveryState::default();
            apply_command(
                &mut state,
                enqueue_command(id.clone(), integration_id, event, false, Utc::now()),
            )
            .map_err(|e| command_error(e, &id))?;
            rows.push(MemoryRow {
                state,
                claims: 0,
                lease_token: None,
                leased_until: None,
            });
            inserted += 1;
        }
        Ok(inserted)
    }

    async fn enqueue_test(
        &self,
        integration_id: &str,
        event: &IntegrationEventRecord,
    ) -> Result<String, IntegrationError> {
        let id = test_delivery_id();
        let mut state = DeliveryState::default();
        apply_command(
            &mut state,
            enqueue_command(id.clone(), integration_id, event, true, Utc::now()),
        )
        .map_err(|e| command_error(e, &id))?;
        self.rows.lock().map_err(store_err)?.push(MemoryRow {
            state,
            claims: 0,
            lease_token: None,
            leased_until: None,
        });
        Ok(id)
    }

    async fn claim_due(
        &self,
        limit: usize,
        lease: Duration,
    ) -> Result<Vec<ClaimedDelivery>, IntegrationError> {
        let now = Utc::now();
        let until = now + chrono::Duration::from_std(lease).unwrap_or(chrono::Duration::zero());
        let mut rows = self.rows.lock().map_err(store_err)?;
        let mut claimed = Vec::new();
        for row in rows.iter_mut().filter(|r| {
            r.state.status().is_some_and(|s| s.is_due_state())
                && r.state.next_attempt_at.is_some_and(|t| t <= now)
                && r.leased_until.is_none_or(|t| t < now)
        }) {
            if claimed.len() >= limit {
                break;
            }
            row.claims += 1;
            let token = uuid::Uuid::new_v4().to_string();
            row.lease_token = Some(token.clone());
            row.leased_until = Some(until);
            if let Some(delivery) = EventDelivery::from_state(&row.state) {
                claimed.push(ClaimedDelivery {
                    delivery,
                    lease_token: token,
                    attempt: row.claims,
                });
            }
        }
        Ok(claimed)
    }

    async fn record_attempt(
        &self,
        claim: &ClaimedDelivery,
        result: AttemptResult,
        at: DateTime<Utc>,
    ) -> Result<bool, IntegrationError> {
        let mut rows = self.rows.lock().map_err(store_err)?;
        let row = rows
            .iter_mut()
            .find(|r| r.state.delivery_id == claim.delivery.id)
            .ok_or_else(|| IntegrationError::NotFound(claim.delivery.id.clone()))?;
        if row.lease_token.as_deref() != Some(claim.lease_token.as_str()) {
            return Ok(false);
        }
        apply_command(
            &mut row.state,
            DeliveryCommand::RecordAttempt {
                attempt: claim.attempt,
                result,
                at,
            },
        )
        .map_err(|e| command_error(e, &claim.delivery.id))?;
        row.lease_token = None;
        row.leased_until = None;
        Ok(true)
    }

    async fn list_deliveries(
        &self,
        integration_id: &str,
        limit: usize,
    ) -> Result<Vec<EventDelivery>, IntegrationError> {
        let rows = self.rows.lock().map_err(store_err)?;
        let mut out: Vec<_> = rows
            .iter()
            .filter(|r| r.state.integration_id == integration_id)
            .filter_map(|r| EventDelivery::from_state(&r.state))
            .collect();
        out.sort_by_key(|d| std::cmp::Reverse(d.created_at));
        out.truncate(limit);
        Ok(out)
    }

    async fn resend(
        &self,
        integration_id: &str,
        id: &str,
        by: &str,
    ) -> Result<(), IntegrationError> {
        let mut rows = self.rows.lock().map_err(store_err)?;
        let row = rows
            .iter_mut()
            .find(|r| r.state.delivery_id == id && r.state.integration_id == integration_id)
            .ok_or_else(|| IntegrationError::NotFound(id.to_string()))?;
        apply_command(
            &mut row.state,
            DeliveryCommand::RequestResend {
                by: by.to_string(),
                at: Utc::now(),
            },
        )
        .map_err(|e| command_error(e, id))?;
        Ok(())
    }

    async fn prune_terminal(&self, older_than: Duration) -> Result<usize, IntegrationError> {
        let cutoff =
            Utc::now() - chrono::Duration::from_std(older_than).unwrap_or(chrono::Duration::zero());
        let mut rows = self.rows.lock().map_err(store_err)?;
        let before = rows.len();
        rows.retain(|r| {
            let terminal = r.state.status().is_some_and(|s| !s.is_due_state());
            !(terminal && r.state.updated_at.is_some_and(|t| t < cutoff))
        });
        Ok(before - rows.len())
    }
}
