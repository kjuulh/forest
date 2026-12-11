---
type: Decision
title: Release display reads can wait for a committed write
description: Read the active release display generation by default and use the persisted Mire checkpoint to wait for a committed release change.
status: stable
tags: [releases, projections, persistence]
---

Ordinary attempt lists and exact display reads use a healthy active generation.
A generation switch is checked in the same writer-database snapshot as the
projected rows. Explicit strong reads, prefixes, missing or incomplete exact
rows, and an unavailable generation use authoritative reads. Approval and
rejection use authoritative reads for both selection and mutation. Set
`FOREST_RELEASE_PROJECTION_STRONG_READS=true` to keep rebuilding and shadowing
while bypassing projected responses and disabling receipt waits.

A successful write can return an opaque receipt bound to its organisation,
project and intent. `WatchReleaseIntent` accepts a full intent UUID and the
receipt, or selects that intent's latest committed notice. It waits at most
three seconds for the registered Mire checkpoint and checks that the active
generation contains at least the receipt's stream version. Mire compares the
committed `(transaction_id, global_position)` tuple and uses local and optional
NATS wakes; a lost wake falls back to the subscription's primary-key row. A
timeout, unavailable generation or refused receipt is not a deploy outcome.

`forest.projection.runner_up` reports runner and progress-read availability.
`forest.projection.receipt_stalls` counts receipt waits that timed out with the
same durable checkpoint at both ends of the wait. Counter increments survive
the gap between metric exports. Both signals use `projection` and `generation`
labels. An idle checkpoint is not a lag signal. Route to `platform-p2`.
