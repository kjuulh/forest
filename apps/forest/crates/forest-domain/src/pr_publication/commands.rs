use std::num::NonZeroU64;

use mire::Command;

use super::*;

#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum PublicationError {
    #[error("annotation inputs have changed")]
    StaleCursor,
    #[error("annotation delivery claim is no longer current")]
    StaleClaim,
    #[error("pull request publication does not exist")]
    NotObserved,
    #[error("pull request identity does not match this stream")]
    IdentityMismatch,
    #[error("a merged pull request cannot change its head or merge commit")]
    MergedRevisionChanged,
    #[error("re-request does not identify this revision's known check")]
    UnknownCheck,
    #[error("publication sequence is exhausted")]
    SequenceExhausted,
}

pub enum PublicationCommand {
    /// Capture the cursor before fetching authoritative metadata. An old fetch
    /// cannot rewind a newer head just because a webhook arrived out of order.
    Observe {
        expected_cursor: u64,
        key: PullRequestKey,
        head: CommitSha,
        phase: PullRequestPhase,
    },
    /// Caller verifies the authenticated re-request refers to a terminal check.
    Rerequest {
        expected_cursor: u64,
        provider_id: NonZeroU64,
    },
    /// `None` withdraws publication for that surface. Use it when consent is
    /// revoked; the controller also checks consent immediately before sending.
    SetDesired {
        expected_cursor: u64,
        desired: Desired,
    },
    /// The caller serialises provider calls with its writer lease. Reclaiming
    /// after a lost lease supersedes the old acknowledgement fence.
    Claim {
        expected_cursor: u64,
        surface: Surface,
        /// Reconcile even an acknowledged hash after reported deletion or
        /// drift. Never schedules an effect for a withdrawn surface.
        reconcile: bool,
    },
    RecordDelivery {
        surface: Surface,
        claim: Claim,
        outcome: DeliveryOutcome,
    },
}

impl Command for PublicationCommand {
    type Aggregate = Publication;
    type Error = PublicationError;
    type Events = Option<PublicationEvent>;

    fn handle(self, state: &Publication) -> Result<Self::Events, Self::Error> {
        use PublicationCommand::{Claim as ClaimDelivery, *};
        match self {
            Observe {
                expected_cursor,
                key,
                head,
                phase,
            } => state.observe_command(expected_cursor, key, head, phase),
            Rerequest {
                expected_cursor,
                provider_id,
            } => state.rerequest(expected_cursor, provider_id),
            SetDesired {
                expected_cursor,
                desired,
            } => state.set_desired(expected_cursor, desired),
            ClaimDelivery {
                expected_cursor,
                surface,
                reconcile,
            } => state.claim(expected_cursor, surface, reconcile),
            RecordDelivery {
                surface,
                claim,
                outcome,
            } => state.record_delivery(surface, claim, outcome),
        }
    }
}

impl Publication {
    fn observe_command(
        &self,
        expected: u64,
        key: PullRequestKey,
        head: CommitSha,
        phase: PullRequestPhase,
    ) -> Result<Option<PublicationEvent>, PublicationError> {
        use PublicationError::*;
        self.check_cursor(expected)?;
        if self.key.is_some_and(|known| known != key) {
            return Err(IdentityMismatch);
        }
        let generation = match self.revision {
            None => NonZeroU64::MIN,
            // A newer identical observation must still consume its cursor:
            // a delayed read from a transient state may share this cursor.
            Some(prior) if prior.head == head && prior.phase == phase => prior.generation,
            Some(Revision {
                phase: PullRequestPhase::Merged { .. },
                ..
            }) => return Err(MergedRevisionChanged),
            Some(prior) if prior.head != head || reopens(prior.phase, phase) => {
                next_generation(prior.generation)?
            }
            Some(prior) => prior.generation,
        };
        self.observed_event(
            key,
            Revision {
                generation,
                head,
                phase,
            },
        )
        .map(Some)
    }

    fn rerequest(
        &self,
        expected: u64,
        provider_id: NonZeroU64,
    ) -> Result<Option<PublicationEvent>, PublicationError> {
        self.check_cursor(expected)?;
        let key = self.key.ok_or(PublicationError::NotObserved)?;
        let mut revision = self.revision.ok_or(PublicationError::NotObserved)?;
        if self.check.provider_id != Some(provider_id) {
            return Err(PublicationError::UnknownCheck);
        }
        revision.generation = next_generation(revision.generation)?;
        self.observed_event(key, revision).map(Some)
    }

    fn observed_event(
        &self,
        key: PullRequestKey,
        revision: Revision,
    ) -> Result<PublicationEvent, PublicationError> {
        let retired_check = self
            .revision
            .filter(|old| old.generation != revision.generation && self.check.attempted)
            .map(|old| RetiredCheck {
                head: old.head,
                generation: old.generation,
                provider_id: self.check.provider_id,
            });
        Ok(PublicationEvent::Observed {
            cursor: self.next_cursor()?,
            key,
            revision,
            retired_check,
        })
    }

    fn set_desired(
        &self,
        expected: u64,
        desired: Desired,
    ) -> Result<Option<PublicationEvent>, PublicationError> {
        self.check_cursor(expected)?;
        self.revision.ok_or(PublicationError::NotObserved)?;
        // An identical desired observation is still an authority barrier.
        // The fold preserves unchanged slots; this does not queue a write.
        Ok(Some(PublicationEvent::DesiredSet {
            cursor: self.next_cursor()?,
            desired,
        }))
    }

    fn claim(
        &self,
        expected: u64,
        surface: Surface,
        reconcile: bool,
    ) -> Result<Option<PublicationEvent>, PublicationError> {
        self.check_cursor(expected)?;
        let revision = self.revision.ok_or(PublicationError::NotObserved)?;
        let key = self.key.ok_or(PublicationError::NotObserved)?;
        let slot = self.slot(surface);
        let Some(payload) = slot
            .desired
            .filter(|&payload| reconcile || slot.delivered != Some(payload))
        else {
            return Ok(None);
        };
        let claim = Claim {
            key,
            fence: self.next_cursor()?,
            generation: revision.generation,
            payload,
        };
        Ok(Some(PublicationEvent::Claimed { surface, claim }))
    }

    fn record_delivery(
        &self,
        surface: Surface,
        claim: Claim,
        outcome: DeliveryOutcome,
    ) -> Result<Option<PublicationEvent>, PublicationError> {
        if self.slot(surface).claim != Some(claim) {
            return Err(PublicationError::StaleClaim);
        }
        Ok(Some(PublicationEvent::DeliveryRecorded {
            cursor: self.next_cursor()?,
            surface,
            claim,
            outcome,
        }))
    }

    fn check_cursor(&self, expected: u64) -> Result<(), PublicationError> {
        (expected == self.cursor)
            .then_some(())
            .ok_or(PublicationError::StaleCursor)
    }

    fn next_cursor(&self) -> Result<u64, PublicationError> {
        self.cursor
            .checked_add(1)
            .ok_or(PublicationError::SequenceExhausted)
    }
}

fn reopens(from: PullRequestPhase, to: PullRequestPhase) -> bool {
    matches!(
        (from, to),
        (PullRequestPhase::ClosedUnmerged, PullRequestPhase::Open)
    )
}

fn next_generation(generation: NonZeroU64) -> Result<NonZeroU64, PublicationError> {
    generation
        .checked_add(1)
        .ok_or(PublicationError::SequenceExhausted)
}
