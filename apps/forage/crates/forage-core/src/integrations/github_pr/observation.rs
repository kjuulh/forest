//! Normalise an already signature-verified GitHub delivery for durable intake.
//! Hints never authorise credentials, plans, effects, or lifecycle transitions.

use std::borrow::Cow;
use std::num::NonZeroU64;

use serde::{Deserialize, Serialize};
use uuid::Uuid;

const MAX_BYTES: usize = 1024 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Observation {
    pub delivery_id: Uuid,
    pub installation_id: NonZeroU64,
    pub repository_id: NonZeroU64,
    pub hint: Hint,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Hint {
    PullRequest { number: NonZeroU64 },
    BranchMoved,
    ValidationFinished { check_run_id: NonZeroU64 },
    CheckRerequested { check_run_id: NonZeroU64 },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum InvalidObservation {
    #[error("invalid GitHub delivery id")]
    Delivery,
    #[error("GitHub observation exceeds the ingestion limit")]
    TooLarge,
    #[error("invalid GitHub observation")]
    Payload,
}

#[derive(Deserialize)]
struct Envelope<'a> {
    installation: Id,
    repository: Id,
    #[serde(borrow)]
    action: Option<&'a str>,
    #[serde(borrow, rename = "ref")]
    branch_ref: Option<Cow<'a, str>>,
    number: Option<NonZeroU64>,
    pull_request: Option<Pull>,
    check_run: Option<Check>,
}

#[derive(Deserialize)]
struct Id {
    id: NonZeroU64,
}

#[derive(Deserialize)]
struct Pull {
    number: NonZeroU64,
    base: Base,
}

#[derive(Deserialize)]
struct Base {
    repo: Id,
}

#[derive(Deserialize)]
struct Check {
    id: NonZeroU64,
    app: Id,
}

/// The caller checks the webhook signature before decoding, binds installation
/// and repository to the tenant, and durably deduplicates `delivery_id` before
/// acknowledging an accepted observation. The subscriber re-reads current PR
/// and check state; these hints contain neither trusted outcomes nor Git refs.
pub fn decode_verified(
    event: &str,
    delivery_id: &str,
    body: &[u8],
    our_app: NonZeroU64,
    validation_app: NonZeroU64,
) -> Result<Option<Observation>, InvalidObservation> {
    if !matches!(event, "pull_request" | "push" | "check_run") {
        return Ok(None);
    }
    if body.len() > MAX_BYTES {
        return Err(InvalidObservation::TooLarge);
    }
    let payload: Envelope<'_> =
        serde_json::from_slice(body).map_err(|_| InvalidObservation::Payload)?;
    let hint = match event {
        "pull_request"
            if matches!(
                payload.action,
                Some(
                    "opened"
                        | "synchronize"
                        | "reopened"
                        | "ready_for_review"
                        | "edited"
                        | "closed"
                )
            ) =>
        {
            let pull = payload.pull_request.ok_or(InvalidObservation::Payload)?;
            if pull.base.repo.id != payload.repository.id || Some(pull.number) != payload.number {
                return Err(InvalidObservation::Payload);
            }
            Hint::PullRequest {
                number: pull.number,
            }
        }
        "push"
            if payload
                .branch_ref
                .as_deref()
                .and_then(|reference| reference.strip_prefix("refs/heads/"))
                .is_some_and(|branch| !branch.is_empty()) =>
        {
            Hint::BranchMoved
        }
        "check_run" if matches!(payload.action, Some("completed" | "rerequested")) => {
            let check = payload.check_run.ok_or(InvalidObservation::Payload)?;
            match payload.action {
                Some("completed") if check.app.id == validation_app && check.app.id != our_app => {
                    Hint::ValidationFinished {
                        check_run_id: check.id,
                    }
                }
                Some("rerequested") if check.app.id == our_app => Hint::CheckRerequested {
                    check_run_id: check.id,
                },
                _ => return Ok(None),
            }
        }
        _ => return Ok(None),
    };
    let delivery_id = Uuid::try_parse(delivery_id).map_err(|_| InvalidObservation::Delivery)?;
    if delivery_id.is_nil() {
        return Err(InvalidObservation::Delivery);
    }
    Ok(Some(Observation {
        delivery_id,
        installation_id: payload.installation.id,
        repository_id: payload.repository.id,
        hint,
    }))
}

#[cfg(test)]
mod tests;
