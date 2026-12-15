use mire::Command;

use super::*;

const A: CommitSha = [1; 20];
const B: CommitSha = [2; 20];
const FIRST: PayloadHash = [7; 32];
const SECOND: PayloadHash = [8; 32];
const STICKY: NonZeroU64 = NonZeroU64::MIN;
const CHECK: NonZeroU64 = NonZeroU64::new(2).unwrap();
const BOTH: Desired = Desired {
    comment: Some(FIRST),
    check: Some(FIRST),
};

fn key() -> PullRequestKey {
    PullRequestKey {
        organisation: Uuid::from_u128(17),
        installation: STICKY,
        repository: CHECK,
        number: STICKY,
    }
}

fn apply(
    state: &mut Publication,
    cmd: PublicationCommand,
) -> Result<Option<PublicationEvent>, PublicationError> {
    let event = cmd.handle(state)?;
    if let Some(event) = &event {
        state.apply(event);
    }
    Ok(event)
}

fn observe(state: &mut Publication, head: CommitSha, phase: PullRequestPhase) -> PublicationEvent {
    let expected_cursor = state.cursor();
    apply(
        state,
        PublicationCommand::Observe {
            expected_cursor,
            key: key(),
            head,
            phase,
        },
    )
    .unwrap()
    .unwrap()
}

fn desired(state: &mut Publication, desired: Desired) {
    let expected_cursor = state.cursor();
    apply(
        state,
        PublicationCommand::SetDesired {
            expected_cursor,
            desired,
        },
    )
    .unwrap();
}

fn claim(state: &mut Publication, surface: Surface) -> Option<Claim> {
    let expected_cursor = state.cursor();
    apply(
        state,
        PublicationCommand::Claim {
            expected_cursor,
            surface,
            reconcile: false,
        },
    )
    .unwrap()
    .map(|event| match event {
        PublicationEvent::Claimed { claim, .. } => claim,
        _ => panic!("expected a claim event"),
    })
}

fn delivered(
    state: &mut Publication,
    surface: Surface,
    claim: Claim,
    provider_id: NonZeroU64,
) -> Result<Option<PublicationEvent>, PublicationError> {
    apply(
        state,
        PublicationCommand::RecordDelivery {
            surface,
            claim,
            outcome: DeliveryOutcome::Delivered { provider_id },
        },
    )
}

#[test]
fn new_head_retires_an_attempted_check_but_keeps_the_sticky_comment() {
    let mut state = Publication::default();
    observe(&mut state, A, PullRequestPhase::Open);
    desired(&mut state, BOTH);
    let sticky = claim(&mut state, Surface::Comment).unwrap();
    delivered(&mut state, Surface::Comment, sticky, STICKY).unwrap();
    let ambiguous = claim(&mut state, Surface::Check).unwrap();
    let old_cursor = state.cursor();
    let new = observe(&mut state, B, PullRequestPhase::Open);
    let Some(Revision {
        generation,
        head: B,
        ..
    }) = state.revision()
    else {
        panic!("expected current head")
    };
    assert_eq!(generation.get(), 2);
    assert!(matches!(
        new,
        PublicationEvent::Observed {
            retired_check: Some(RetiredCheck {
                head: A,
                generation: NonZeroU64::MIN,
                provider_id: None
            }),
            ..
        }
    ));
    assert_eq!(state.provider_id(Surface::Comment), Some(STICKY));
    assert_eq!(state.provider_id(Surface::Check), None);
    assert_eq!(state.desired(), Desired::default());
    assert_eq!(
        delivered(&mut state, Surface::Check, ambiguous, CHECK),
        Err(PublicationError::StaleClaim)
    );
    assert_eq!(
        PublicationCommand::Observe {
            expected_cursor: old_cursor,
            key: key(),
            head: A,
            phase: PullRequestPhase::Open
        }
        .handle(&state),
        Err(PublicationError::StaleCursor)
    );
}

#[test]
fn close_and_merge_reuse_the_current_check_but_reopening_and_rerequesting_do_not() {
    let mut state = Publication::default();
    observe(&mut state, A, PullRequestPhase::Open);
    desired(&mut state, BOTH);
    let check = claim(&mut state, Surface::Check).unwrap();
    delivered(&mut state, Surface::Check, check, CHECK).unwrap();
    let opened = state.revision().unwrap().generation;
    observe(&mut state, A, PullRequestPhase::ClosedUnmerged);
    assert_eq!(state.revision().unwrap().generation, opened);
    assert_eq!(state.provider_id(Surface::Check), Some(CHECK));
    let reopened = observe(&mut state, A, PullRequestPhase::Open);
    assert!(matches!(
        reopened,
        PublicationEvent::Observed {
            retired_check: Some(RetiredCheck {
                provider_id: Some(CHECK),
                ..
            }),
            ..
        }
    ));
    assert_eq!(state.revision().unwrap().generation.get(), 2);
    desired(&mut state, BOTH);
    let check = claim(&mut state, Surface::Check).unwrap();
    delivered(&mut state, Surface::Check, check, CHECK).unwrap();
    observe(&mut state, A, PullRequestPhase::Merged { commit: B });
    assert_eq!(state.revision().unwrap().generation.get(), 2);
    assert_eq!(state.provider_id(Surface::Check), Some(CHECK));
    let expected_cursor = state.cursor();
    assert_eq!(
        PublicationCommand::Observe {
            expected_cursor,
            key: key(),
            head: A,
            phase: PullRequestPhase::Open
        }
        .handle(&state),
        Err(PublicationError::MergedRevisionChanged)
    );
    apply(
        &mut state,
        PublicationCommand::Rerequest {
            expected_cursor,
            provider_id: CHECK,
        },
    )
    .unwrap();
    assert_eq!(state.revision().unwrap().generation.get(), 3);
    assert_eq!(state.provider_id(Surface::Check), None);
    assert_eq!(
        PublicationCommand::Rerequest {
            expected_cursor: state.cursor(),
            provider_id: CHECK
        }
        .handle(&state),
        Err(PublicationError::UnknownCheck)
    );
}

#[test]
fn independent_delivery_fences_reconcile_after_a_lost_claim_or_payload_change() {
    let mut state = Publication::default();
    observe(&mut state, A, PullRequestPhase::Open);
    desired(&mut state, BOTH);
    let first = claim(&mut state, Surface::Comment).unwrap();
    let check = claim(&mut state, Surface::Check).unwrap();
    let retry = claim(&mut state, Surface::Comment).unwrap();
    assert_eq!(
        delivered(&mut state, Surface::Comment, first, STICKY),
        Err(PublicationError::StaleClaim)
    );
    desired(
        &mut state,
        Desired {
            comment: Some(SECOND),
            check: Some(FIRST),
        },
    );
    assert_eq!(
        delivered(&mut state, Surface::Comment, retry, STICKY),
        Err(PublicationError::StaleClaim)
    );
    delivered(&mut state, Surface::Check, check, CHECK).unwrap();
    assert!(claim(&mut state, Surface::Check).is_none());
    let current = claim(&mut state, Surface::Comment).unwrap();
    assert_eq!(current.payload, SECOND);
    apply(
        &mut state,
        PublicationCommand::RecordDelivery {
            surface: Surface::Comment,
            claim: current,
            outcome: DeliveryOutcome::Failed {
                reason: DeliveryFailure::AmbiguousWrite,
            },
        },
    )
    .unwrap();
    assert_eq!(
        state.failure(Surface::Comment),
        Some(DeliveryFailure::AmbiguousWrite)
    );
    let repair = claim(&mut state, Surface::Comment).unwrap();
    delivered(&mut state, Surface::Comment, repair, STICKY).unwrap();
    assert!(claim(&mut state, Surface::Comment).is_none());
    let expected_cursor = state.cursor();
    assert!(
        apply(
            &mut state,
            PublicationCommand::Claim {
                expected_cursor,
                surface: Surface::Comment,
                reconcile: true
            }
        )
        .unwrap()
        .is_some()
    );
}

#[test]
fn a_withdrawn_surface_refuses_effects_and_acknowledgements() {
    let mut state = Publication::default();
    observe(&mut state, A, PullRequestPhase::Open);
    desired(&mut state, BOTH);
    let in_flight = claim(&mut state, Surface::Comment).unwrap();
    desired(&mut state, Desired::default());
    let expected_cursor = state.cursor();
    assert!(
        apply(
            &mut state,
            PublicationCommand::Claim {
                expected_cursor,
                surface: Surface::Comment,
                reconcile: true
            }
        )
        .unwrap()
        .is_none()
    );
    assert_eq!(
        delivered(&mut state, Surface::Comment, in_flight, STICKY),
        Err(PublicationError::StaleClaim)
    );
    desired(
        &mut state,
        Desired {
            comment: Some(FIRST),
            check: None,
        },
    );
    assert!(claim(&mut state, Surface::Check).is_none());
    assert!(claim(&mut state, Surface::Comment).is_some());
}

#[test]
fn identical_authoritative_reads_fence_delayed_observations_without_republishing() {
    let mut state = Publication::default();
    observe(&mut state, A, PullRequestPhase::Open);
    desired(&mut state, BOTH);
    let sticky = claim(&mut state, Surface::Comment).unwrap();
    delivered(&mut state, Surface::Comment, sticky, STICKY).unwrap();

    let previously_read_close = PublicationCommand::Observe {
        expected_cursor: state.cursor(),
        key: key(),
        head: A,
        phase: PullRequestPhase::ClosedUnmerged,
    };
    observe(&mut state, A, PullRequestPhase::Open);
    assert_eq!(
        previously_read_close.handle(&state),
        Err(PublicationError::StaleCursor)
    );
    assert!(claim(&mut state, Surface::Comment).is_none());

    desired(&mut state, Desired::default());
    let previously_rendered = PublicationCommand::SetDesired {
        expected_cursor: state.cursor(),
        desired: BOTH,
    };
    desired(&mut state, Desired::default());
    assert_eq!(
        previously_rendered.handle(&state),
        Err(PublicationError::StaleCursor)
    );
    assert!(claim(&mut state, Surface::Comment).is_none());
}

#[test]
fn matching_local_fences_cannot_acknowledge_delivery_on_another_stream() {
    let mut first = Publication::default();
    let mut second = Publication::default();
    let different_tenant = PullRequestKey {
        organisation: Uuid::from_u128(18),
        ..key()
    };
    observe(&mut first, A, PullRequestPhase::Open);
    apply(
        &mut second,
        PublicationCommand::Observe {
            expected_cursor: 0,
            key: different_tenant,
            head: A,
            phase: PullRequestPhase::Open,
        },
    )
    .unwrap();
    desired(&mut first, BOTH);
    desired(&mut second, BOTH);
    let foreign = claim(&mut first, Surface::Comment).unwrap();
    let local = claim(&mut second, Surface::Comment).unwrap();
    assert_eq!(
        (foreign.fence, foreign.generation, foreign.payload),
        (local.fence, local.generation, local.payload)
    );
    assert_eq!(
        delivered(&mut second, Surface::Comment, foreign, CHECK),
        Err(PublicationError::StaleClaim)
    );
    assert_eq!(second.provider_id(Surface::Comment), None);
    delivered(&mut second, Surface::Comment, local, STICKY).unwrap();
    assert_eq!(second.provider_id(Surface::Comment), Some(STICKY));
}

#[test]
fn stream_identity_separates_tenants_and_snapshot_preserves_the_claim_fence() {
    let mut state = Publication::default();
    observe(&mut state, A, PullRequestPhase::Open);
    let other = PullRequestKey {
        organisation: Uuid::from_u128(18),
        ..key()
    };
    assert_ne!(other.stream_id(), key().stream_id());
    assert_eq!(
        PublicationCommand::Observe {
            expected_cursor: state.cursor(),
            key: other,
            head: A,
            phase: PullRequestPhase::Open
        }
        .handle(&state),
        Err(PublicationError::IdentityMismatch)
    );
    desired(&mut state, BOTH);
    let check = claim(&mut state, Surface::Check).unwrap();
    let mut hydrated: Publication =
        serde_json::from_slice(&serde_json::to_vec(&state).unwrap()).unwrap();
    assert_eq!(hydrated, state);
    delivered(&mut hydrated, Surface::Check, check, CHECK).unwrap();
    assert_eq!(hydrated.provider_id(Surface::Check), Some(CHECK));
}
