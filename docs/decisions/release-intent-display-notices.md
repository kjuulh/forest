---
type: Decision
title: Release display changes carry transactional notices
description: Existing authoritative release writes append compact Mire notices in the same transaction, without changing how release commands decide or how readers are authorized.
resource: https://github.com/understory-io/forest/blob/main/apps/forest/crates/forest-server/src/persistence/repositories/release_intent_display_capture.rs
tags: [releases, mire, persistence]
status: stable
generated: { by: omp/openai-codex-gpt-6.2-sol, at: 2026-12-11T00:00:00Z }
---

Legacy release tables remain authoritative. After changing a fact used to
show an intent, append one `IntentDisplayChanged` per affected intent before
committing, after taking all source locks. The notice holds only organisation,
project and intent UUIDs. No release payloads, logs, or reasons
are copied. The same rollback discards both records. Capture does not change
the read path and does not backfill notices for writes by older server versions.

## Write coverage

- [x] `release_registry`: direct, failed and pipeline intent creation; pipeline
  conflict updates still touch the source timestamp.
- [x] `release_event_store`: queued and failed steps, force cancellation and
  all state transitions; finalizing a direct intent has its own notice.
- [x] `intent_coordinator`: all stage transitions and newly scheduled steps;
  timer-only evaluation does not emit a notice.
- [x] `grpc/release` and `plan_guard`: approve, reject, retire and supersede a plan.
- [x] `webhooks`: terminal step transition, not duplicate notifications.
- [x] `release_jobs`: claim (one notice for assigned plus started), completion,
  lease expiry, interruption and requeue; losing a fence does not emit.
- [x] `scheduler`, `grpc/runner`, watchdogs: status changes use release event
  store/job transitions; plan output, logs, heartbeat and job-only writes are
  not display facts and emit no notice.
- [x] Annotations are immutable after insertion. Project edits do not change
  the intent's identity. No application write deletes an intent or its steps
  in this revision. Manual SQL against release history is not a supported
  capture path; a generation built after such a repair must scan source facts.
