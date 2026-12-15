//! Publication bookkeeping, not a notification worker. The caller verifies
//! tenant binding, consent and authoritative GitHub/Forest facts before
//! commanding the stream. Provider calls happen only after a committed claim
//! and outside the write transaction, under a controller-owned writer lease.

mod commands;
#[cfg(test)]
mod tests;

pub use commands::{PublicationCommand, PublicationError};

use std::num::NonZeroU64;

use mire::Aggregate;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

pub type CommitSha = [u8; 20];
pub type PayloadHash = [u8; 32];

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct PullRequestKey {
    pub organisation: Uuid,
    pub installation: NonZeroU64,
    pub repository: NonZeroU64,
    pub number: NonZeroU64,
}

impl PullRequestKey {
    pub fn stream_id(&self) -> String {
        format!(
            "{}/{}/{}/{}",
            self.organisation, self.installation, self.repository, self.number
        )
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PullRequestPhase {
    Open,
    ClosedUnmerged,
    Merged { commit: CommitSha },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Revision {
    pub generation: NonZeroU64,
    pub head: CommitSha,
    pub phase: PullRequestPhase,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Surface {
    Comment,
    Check,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Desired {
    pub comment: Option<PayloadHash>,
    pub check: Option<PayloadHash>,
}

/// The claim fence is a durable stream-local sequence, never a GitHub delivery
/// order. A newer claim or revision prevents an old provider result being acked.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Claim {
    pub key: PullRequestKey,
    pub fence: u64,
    pub generation: NonZeroU64,
    pub payload: PayloadHash,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DeliveryFailure {
    Retryable,
    RateLimited,
    PermissionDenied,
    AmbiguousWrite,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DeliveryOutcome {
    Delivered { provider_id: NonZeroU64 },
    Failed { reason: DeliveryFailure },
}

/// Keep retired checks in the versioned projection/outbox, not the snapshot.
/// A check may have been created by an ambiguous call even with no known ID;
/// reconcile it by old head and generation before deciding whether to cancel.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct RetiredCheck {
    pub head: CommitSha,
    pub generation: NonZeroU64,
    pub provider_id: Option<NonZeroU64>,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
struct Slot {
    desired: Option<PayloadHash>,
    delivered: Option<PayloadHash>,
    provider_id: Option<NonZeroU64>,
    claim: Option<Claim>,
    failure: Option<DeliveryFailure>,
    attempted: bool,
}

impl Slot {
    fn set_desired(&mut self, desired: Option<PayloadHash>) {
        if self.desired != desired {
            self.desired = desired;
            self.claim = None;
            self.failure = None;
            if desired.is_none() {
                self.delivered = None;
            }
        }
    }

    fn complete(&mut self, claim: Claim, outcome: DeliveryOutcome) {
        self.claim = None;
        match outcome {
            DeliveryOutcome::Delivered { provider_id } => {
                self.provider_id = Some(provider_id);
                self.delivered = Some(claim.payload);
                self.failure = None;
            }
            DeliveryOutcome::Failed { reason } => {
                // A failed attempt can have changed GitHub, so even the
                // previously acknowledged payload is no longer a safe no-op.
                self.delivered = None;
                self.failure = Some(reason);
            }
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, mire::EventData)]
#[serde(tag = "type", rename_all = "snake_case")]
#[mire(entity = "forest-pr-publication")]
pub enum PublicationEvent {
    Observed {
        cursor: u64,
        key: PullRequestKey,
        revision: Revision,
        retired_check: Option<RetiredCheck>,
    },
    DesiredSet {
        cursor: u64,
        desired: Desired,
    },
    Claimed {
        surface: Surface,
        claim: Claim,
    },
    DeliveryRecorded {
        cursor: u64,
        surface: Surface,
        claim: Claim,
        outcome: DeliveryOutcome,
    },
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Publication {
    key: Option<PullRequestKey>,
    revision: Option<Revision>,
    cursor: u64,
    comment: Slot,
    check: Slot,
}

impl Publication {
    pub fn cursor(&self) -> u64 {
        self.cursor
    }
    pub fn revision(&self) -> Option<Revision> {
        self.revision
    }
    pub fn desired(&self) -> Desired {
        Desired {
            comment: self.comment.desired,
            check: self.check.desired,
        }
    }
    pub fn provider_id(&self, surface: Surface) -> Option<NonZeroU64> {
        self.slot(surface).provider_id
    }
    pub fn failure(&self, surface: Surface) -> Option<DeliveryFailure> {
        self.slot(surface).failure
    }

    fn slot(&self, surface: Surface) -> &Slot {
        match surface {
            Surface::Comment => &self.comment,
            Surface::Check => &self.check,
        }
    }

    fn slot_mut(&mut self, surface: Surface) -> &mut Slot {
        match surface {
            Surface::Comment => &mut self.comment,
            Surface::Check => &mut self.check,
        }
    }

    fn observe(&mut self, key: PullRequestKey, revision: Revision) {
        let same_generation = self
            .revision
            .is_some_and(|prior| prior.generation == revision.generation);
        if self.revision != Some(revision) {
            self.comment.set_desired(None);
            self.check.set_desired(None);
            // Old in-flight writes might reach GitHub after phase/generation
            // changes. Force a fresh reconciliation even for identical bytes.
            self.comment.delivered = None;
            self.check.delivered = None;
        }
        if !same_generation {
            self.check = Slot::default();
        }
        self.key = Some(key);
        self.revision = Some(revision);
    }
}

impl Aggregate for Publication {
    type Event = PublicationEvent;

    fn stream_category() -> &'static str {
        "forest-pr-publication"
    }

    fn apply(&mut self, event: &Self::Event) {
        self.cursor = match *event {
            PublicationEvent::Observed {
                cursor,
                key,
                revision,
                ..
            } => {
                self.observe(key, revision);
                cursor
            }
            PublicationEvent::DesiredSet { cursor, desired } => {
                self.comment.set_desired(desired.comment);
                self.check.set_desired(desired.check);
                cursor
            }
            PublicationEvent::Claimed { surface, claim } => {
                let slot = self.slot_mut(surface);
                slot.claim = Some(claim);
                slot.attempted = true;
                // Until the call is acknowledged, prior content may no longer
                // exist even when desired later flips back to its old hash.
                slot.delivered = None;
                claim.fence
            }
            PublicationEvent::DeliveryRecorded {
                cursor,
                surface,
                claim,
                outcome,
            } => {
                self.slot_mut(surface).complete(claim, outcome);
                cursor
            }
        };
    }
}

impl mire::Snapshot for Publication {
    const SNAPSHOT_VERSION: i32 = 1;
    const SNAPSHOT_FREQUENCY: i64 = 128;
}
