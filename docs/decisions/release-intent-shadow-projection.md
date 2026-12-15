---
type: Decision
title: Build release display projections in shadow
description: Build generation-scoped release display rows and compare them at matching source versions without serving them.
resource: https://github.com/understory-io/forest/blob/main/apps/forest/crates/forest-server/src/infrastructure/runtime/release_intent_projection.rs
status: stable
tags: [releases, projections, persistence]
---

Release commands and reads remain authoritative. After all replicas that write
without transactional display notices have drained, use `forest admin projection
set` with an explicit context to start a new positive generation in strong-read
shadow mode. With no setting, the worker stays off. Each generation scans bounded primary-key
chunks and replays its own fenced Mire subscription. Facts and their stream
heads share a writer-database snapshot. Only a higher stream version replaces
a snapshot, and a tombstone removes its dependent stage and step rows.

The committed barrier follows the completed scan. A generation becomes eligible
for shadow comparison only after its persisted subscription checkpoint covers
the barrier. Shadow samples compare scoped facts at matching source versions;
a version difference is not a content mismatch. Oversized detail remains
on the authoritative path. No reason, policy result, plan, or log is copied.

Use `forest admin projection get` to inspect the revision and the desired and
effective settings. A write requires the current revision, a reason, and the
deployment-wide platform credential. Forest records the actor and reason in
Mire; revisions prevent concurrent operators from silently overwriting each other.

Settings are stored as absolute events, one stream per deployment. These
identifiers are a stored contract; changing any of them stops old settings
loading:

| Identifier | Value |
|---|---|
| Stream | `forest-projection-settings-release-intent-display` |
| Category | `forest-projection-settings` |
| Event type | `forest-projection-settings.settings-changed` |
| Event fields | `values` (`generation`, `strong_reads`, `activate`), `highest_generation`, `reason`, `actor_id`, `actor_type`, `request_id`, `changed_at` |

A stored head is checked before anything acts on it: a positive generation no
higher than `highest_generation`, a non-negative `highest_generation`, and
activation only with a generation. A head that breaks these, like one that
cannot be read or decoded, forces authoritative reads, disables watches and
stops the worker, whatever the environment overrides say.

At revision zero (no settings recorded) the environment flags decide what
runs and serves, as they did when they were the only control: an unset
`FOREST_RELEASE_PROJECTION_STRONG_READS` is false, `FOREST_RELEASE_PROJECTION_ACTIVATE`
alone requests activation, and while `FOREST_RELEASE_PROJECTION_GENERATION`
rebuilds a new generation the generation that already holds the active pointer
keeps running and serving. The differences from the env-only server: the
settings worker is always installed and reads the stream head every two
seconds (and on a NATS wake, through one extra NATS connection), so the first
recorded change takes over without a restart; reads are authoritative until
the first settings sample, within two seconds of start; a settings read that
fails stops the workers and forces authoritative reads until it succeeds; and
`FOREST_RELEASE_PROJECTION_ACTIVATE` without a generation is ignored instead
of refusing to start. From the first recorded change, settings decide: one
generation runs, and it serves only when activation is requested and strong
reads are off.

Accepting an activation request is not cutting over. `forest admin projection
set` accepts a request to activate only when the generation has a `ready_at`,
which records that its checkpoint once covered its barrier. The worker cuts
over later, and only after matching parity and, inside the transaction that
moves the active pointer and holds the settings lock, a fresh check: the
settings revision and effective generation are unchanged, the generation row
(locked) shows the scan complete, and the checkpoint read after the lock is at
or past the barrier. A sample taken before the lock, gone stale by a
checkpoint reset say, therefore cannot move the pointer off a healthy
generation. An active generation is advertised to readers only while a fresh
sample shows the same, so a checkpoint that falls behind its barrier stops
projected reads until it catches up. Projected reads also require strong reads to be off. Enabling
strong reads again restores authoritative reads without stopping the scan;
disabling the generation also stops its worker. Do not reset or reuse a
generation's checkpoint. Replicas re-read committed settings on wake and on
the two-second backstop; failed reads force authoritative responses and disable
watches.
Re-enabling reads for a generation that already holds the active pointer does
not reset its checkpoint or require a new parity pass.

The settings code sits in the layer crates: the rules and the
`SettingsChanged` event in `forest-domain` (`releases::projection_settings`),
the stream read and the guarded write in `forest-persistence`
(`repositories::projection_settings`), `GetProjectionSettings` and
`SetProjectionSettings` in `forest-features`, and the platform-only
interceptor, the Connect adapter and the NATS wake in `forest-infrastructure`.
The write's transaction stays in `forest-persistence`, never in a feature:
there is no aggregate, and its fence covers the generation table and the
active pointer under one advisory lock. It moves into `forest-pipeline` once
that crate holds the write path.

Explicit `FOREST_RELEASE_PROJECTION_GENERATION`,
`FOREST_RELEASE_PROJECTION_ACTIVATE`, and `FOREST_RELEASE_PROJECTION_STRONG_READS`
override their runtime counterparts. `FOREST_RELEASE_PROJECTION_DISABLED`
forces the worker off and authoritative reads regardless of other settings.
A stopped worker is visible as
`forest.projection.runner_up=0`, labeled by projection and generation, and does
not stop authoritative reads. An idle checkpoint is not a lag signal.

The worker logs its first generation observation and subsequent readiness changes, including whether the checkpoint covers the committed barrier. `forest.projection.parity_samples` counts comparable samples by `projection`, `generation`, and `outcome` (`match` or `mismatch`). Incomparable versions do not count.
