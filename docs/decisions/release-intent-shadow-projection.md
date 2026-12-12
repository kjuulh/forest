---
type: Decision
title: Build release display projections in shadow
description: Build generation-scoped release display rows and compare them at matching source versions without serving them.
resource: https://github.com/understory-io/forest/blob/main/apps/forest/crates/forest-server/src/infrastructure/runtime/release_intent_projection.rs
status: stable
tags: [releases, projections, persistence]
---

Release commands and reads remain authoritative. After all replicas that write
without transactional display notices have drained, set
`FOREST_RELEASE_PROJECTION_GENERATION` to a new positive generation. With no
setting, the worker stays off. Each generation scans bounded primary-key
chunks and replays its own fenced Mire subscription. Facts and their stream
heads share a writer-database snapshot. Only a higher stream version replaces
a snapshot, and a tombstone removes its dependent stage and step rows.

The committed barrier follows the completed scan. A generation becomes eligible
for shadow comparison only after its persisted subscription checkpoint covers
the barrier. Shadow samples compare scoped facts at matching source versions;
a version difference is not a content mismatch. Oversized detail remains
on the authoritative path. No reason, policy result, plan, or log is copied.

`FOREST_RELEASE_PROJECTION_ACTIVATE` selects the generation only after the
barrier and matching parity samples. Until projected reads are enabled, this
changes the active pointer but not responses. Keep the prior generation for
rollback; do not reset a live checkpoint. A stopped worker is visible as
`forest.projection.runner_up=0`, labeled by projection and generation, and does
not stop authoritative reads. An idle checkpoint is not a lag signal.

The worker logs its first generation observation and subsequent readiness changes, including whether the checkpoint covers the committed barrier. `forest.projection.parity_samples` counts comparable samples by `projection`, `generation`, and `outcome` (`match` or `mismatch`). Incomparable versions do not count.
