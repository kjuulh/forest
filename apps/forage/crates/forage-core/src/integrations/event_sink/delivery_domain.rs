use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::delivery::EventDeliveryStatus;

pub const STREAM_CATEGORY: &str = "forage-event-delivery";

/// One delivery of one integration event to one integration. The stream ends
/// once the delivery is terminal, apart from a rare resend, so it stays to a
/// few dozen events and has no snapshot. Events carry the integration event
/// payload, which holds no secrets; credentials are resolved per attempt and
/// never recorded.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, mire::EventData)]
#[serde(tag = "type", rename_all = "snake_case")]
#[mire(entity = "forage-event-delivery")]
pub enum DeliveryEvent {
    Enqueued {
        delivery_id: String,
        organisation: String,
        integration_id: String,
        event_id: String,
        event_type: String,
        payload: Value,
        is_test: bool,
        at: DateTime<Utc>,
    },
    AttemptFailed {
        attempt: i32,
        status_code: Option<i32>,
        error: String,
        next_attempt_at: DateTime<Utc>,
        at: DateTime<Utc>,
    },
    Delivered {
        attempt: i32,
        status_code: i32,
        at: DateTime<Utc>,
    },
    Failed {
        attempt: i32,
        status_code: Option<i32>,
        reason: String,
        at: DateTime<Utc>,
    },
    Skipped {
        attempt: i32,
        at: DateTime<Utc>,
    },
    ResendRequested {
        by: String,
        at: DateTime<Utc>,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum DeliveryLifecycle {
    #[default]
    NonExistent,
    Exists(EventDeliveryStatus),
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct DeliveryState {
    pub lifecycle: DeliveryLifecycle,
    pub delivery_id: String,
    pub organisation: String,
    pub integration_id: String,
    pub event_id: String,
    pub event_type: String,
    pub payload: Value,
    pub is_test: bool,
    pub attempts: i32,
    pub next_attempt_at: Option<DateTime<Utc>>,
    pub first_attempt_at: Option<DateTime<Utc>>,
    pub last_status_code: Option<i32>,
    pub last_error: Option<String>,
    pub created_at: Option<DateTime<Utc>>,
    pub updated_at: Option<DateTime<Utc>>,
    pub delivered_at: Option<DateTime<Utc>>,
}

impl DeliveryState {
    pub fn status(&self) -> Option<EventDeliveryStatus> {
        match self.lifecycle {
            DeliveryLifecycle::NonExistent => None,
            DeliveryLifecycle::Exists(s) => Some(s),
        }
    }

    fn attempted(&mut self, attempt: i32, at: DateTime<Utc>) {
        self.attempts = attempt;
        self.first_attempt_at.get_or_insert(at);
        self.updated_at = Some(at);
    }
}

impl mire::Aggregate for DeliveryState {
    type Event = DeliveryEvent;

    fn stream_category() -> &'static str {
        STREAM_CATEGORY
    }

    fn apply(&mut self, event: &DeliveryEvent) {
        match event {
            DeliveryEvent::Enqueued {
                delivery_id,
                organisation,
                integration_id,
                event_id,
                event_type,
                payload,
                is_test,
                at,
            } => {
                *self = DeliveryState {
                    lifecycle: DeliveryLifecycle::Exists(EventDeliveryStatus::Pending),
                    delivery_id: delivery_id.clone(),
                    organisation: organisation.clone(),
                    integration_id: integration_id.clone(),
                    event_id: event_id.clone(),
                    event_type: event_type.clone(),
                    payload: payload.clone(),
                    is_test: *is_test,
                    next_attempt_at: Some(*at),
                    created_at: Some(*at),
                    updated_at: Some(*at),
                    ..DeliveryState::default()
                };
            }
            DeliveryEvent::AttemptFailed {
                attempt,
                status_code,
                error,
                next_attempt_at,
                at,
            } => {
                self.attempted(*attempt, *at);
                self.lifecycle = DeliveryLifecycle::Exists(EventDeliveryStatus::Retrying);
                self.last_status_code = *status_code;
                self.last_error = Some(error.clone());
                self.next_attempt_at = Some(*next_attempt_at);
            }
            DeliveryEvent::Delivered {
                attempt,
                status_code,
                at,
            } => {
                self.attempted(*attempt, *at);
                self.lifecycle = DeliveryLifecycle::Exists(EventDeliveryStatus::Delivered);
                self.last_status_code = Some(*status_code);
                self.last_error = None;
                self.delivered_at = Some(*at);
            }
            DeliveryEvent::Failed {
                attempt,
                status_code,
                reason,
                at,
            } => {
                self.attempted(*attempt, *at);
                self.lifecycle = DeliveryLifecycle::Exists(EventDeliveryStatus::Failed);
                self.last_status_code = *status_code;
                self.last_error = Some(reason.clone());
            }
            DeliveryEvent::Skipped { attempt, at } => {
                self.attempted(*attempt, *at);
                self.lifecycle = DeliveryLifecycle::Exists(EventDeliveryStatus::Skipped);
            }
            DeliveryEvent::ResendRequested { at, .. } => {
                self.lifecycle = DeliveryLifecycle::Exists(EventDeliveryStatus::Pending);
                self.next_attempt_at = Some(*at);
                self.first_attempt_at = None;
                self.updated_at = Some(*at);
            }
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum DeliveryCommandError {
    #[error("the delivery does not exist")]
    NotFound,
    #[error("only failed or skipped deliveries can be resent")]
    NotResendable,
    #[error("the delivery is not awaiting an attempt")]
    NotDue,
    #[error("attempt {attempt} is not newer than the recorded attempt {recorded}")]
    StaleAttempt { attempt: i32, recorded: i32 },
}

/// The result of one attempt, decided by the worker from the sink's answer.
#[derive(Debug, Clone, PartialEq)]
pub enum AttemptResult {
    Delivered {
        status_code: i32,
    },
    Retry {
        status_code: Option<i32>,
        error: String,
        next_attempt_at: DateTime<Utc>,
    },
    Failed {
        status_code: Option<i32>,
        reason: String,
    },
    Skipped,
}

pub enum DeliveryCommand {
    Enqueue {
        delivery_id: String,
        organisation: String,
        integration_id: String,
        event_id: String,
        event_type: String,
        payload: Value,
        is_test: bool,
        at: DateTime<Utc>,
    },
    RecordAttempt {
        attempt: i32,
        result: AttemptResult,
        at: DateTime<Utc>,
    },
    RequestResend {
        by: String,
        at: DateTime<Utc>,
    },
}

impl mire::Command for DeliveryCommand {
    type Aggregate = DeliveryState;
    type Error = DeliveryCommandError;
    type Events = Vec<DeliveryEvent>;

    fn handle(self, state: &DeliveryState) -> Result<Self::Events, Self::Error> {
        match self {
            DeliveryCommand::Enqueue {
                delivery_id,
                organisation,
                integration_id,
                event_id,
                event_type,
                payload,
                is_test,
                at,
            } => match state.lifecycle {
                DeliveryLifecycle::NonExistent => Ok(vec![DeliveryEvent::Enqueued {
                    delivery_id,
                    organisation,
                    integration_id,
                    event_id,
                    event_type,
                    payload,
                    is_test,
                    at,
                }]),
                DeliveryLifecycle::Exists(_) => Ok(vec![]),
            },
            DeliveryCommand::RecordAttempt {
                attempt,
                result,
                at,
            } => {
                let status = state.status().ok_or(DeliveryCommandError::NotFound)?;
                if !status.is_due_state() {
                    return Err(DeliveryCommandError::NotDue);
                }
                if attempt <= state.attempts {
                    return Err(DeliveryCommandError::StaleAttempt {
                        attempt,
                        recorded: state.attempts,
                    });
                }
                Ok(vec![match result {
                    AttemptResult::Delivered { status_code } => DeliveryEvent::Delivered {
                        attempt,
                        status_code,
                        at,
                    },
                    AttemptResult::Retry {
                        status_code,
                        error,
                        next_attempt_at,
                    } => DeliveryEvent::AttemptFailed {
                        attempt,
                        status_code,
                        error,
                        next_attempt_at,
                        at,
                    },
                    AttemptResult::Failed {
                        status_code,
                        reason,
                    } => DeliveryEvent::Failed {
                        attempt,
                        status_code,
                        reason,
                        at,
                    },
                    AttemptResult::Skipped => DeliveryEvent::Skipped { attempt, at },
                }])
            }
            DeliveryCommand::RequestResend { by, at } => match state.status() {
                None => Err(DeliveryCommandError::NotFound),
                Some(EventDeliveryStatus::Failed | EventDeliveryStatus::Skipped) => {
                    Ok(vec![DeliveryEvent::ResendRequested { by, at }])
                }
                Some(_) => Err(DeliveryCommandError::NotResendable),
            },
        }
    }
}

/// The delivery id for an integration event: deterministic, so a replayed
/// event resolves to the same stream and enqueues nothing.
pub fn delivery_id(integration_id: &str, event_id: &str) -> String {
    uuid::Uuid::new_v5(
        &uuid::Uuid::NAMESPACE_OID,
        format!("forage-event-delivery/{integration_id}/{event_id}").as_bytes(),
    )
    .to_string()
}

/// A test delivery is never deduplicated against real ones.
pub fn test_delivery_id() -> String {
    uuid::Uuid::now_v7().to_string()
}

#[cfg(test)]
#[path = "delivery_domain_tests.rs"]
mod tests;
