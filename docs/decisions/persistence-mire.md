---
type: Decision
title: Persistence on mire
description: New state in forest and forage is event-sourced with mire; plain tables are projections, destroyable secret material, or documented exceptions.
resource: https://github.com/understory-io/forest/blob/main/apps/forest/crates/forest-server/src/domains/mod.rs
tags: [persistence, mire, event-sourcing]
status: stable
generated: { by: claude-code/claude-opus-5-5, at: 2026-12-02T14:00:00Z }
---

**All new persistence uses mire.** Kasper, 2 December 2026: "all persistence should use mire". He added that secret tokens and ciphertext must live in a separate, ordinary PostgreSQL store, "because they can't be part of our mire live forever kind of data".

## Decision

- New entities are mire aggregates with pure commands. Their read models are projections guarded by stream version, written in the same transaction as the events.
- Secret material lives outside the event log, in a table that a delete or rotation overwrites. Events reference it by metadata only.
- Forage adopts mire for event deliveries. A claim lease is an ephemeral column on the queue projection.
- Existing raw stores (releases, plans, sessions, tokens) are debt. They move stream by stream in their own changes, and are not extended with new state.

## Considered

The code review argued that a lease queue such as Forage's deliveries should stay a plain table, since the event-sourcing guidance discourages event-sourcing pure queue mechanics. We event-source the delivery **lifecycle** (enqueued, attempts, delivered, failed, resend), which is history worth keeping, and keep only the lease as queue state.

## Consequences

- Every write runs the same unit-of-work shape, and history (who changed a secret and when, every delivery attempt) comes from the streams.
- A projection can be rebuilt. forest-server has no projection runner yet, so a rebuild is a deliberate job.
- More write amplification than plain updates. That's acceptable at Forest's volumes.

The rules and the full list of exceptions are in [Persistence](/architecture/persistence.md).
