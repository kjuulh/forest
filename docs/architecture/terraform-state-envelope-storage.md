---
type: Architecture
title: Protected Terraform state storage
description: How Forest fences state publication, resolves lost acknowledgements and preserves exact object versions for recovery.
resource: https://github.com/understory-io/forest/blob/main/apps/forest/crates/forest-server/src/destinations/terraformv1.rs
tags: [terraform, state, persistence, recovery]
status: draft
generated: { by: claude-code/openai-codex-gpt-6.2-sol, at: 2026-12-10T14:16:26Z }
---

Status: historical design. Forest no longer serves the fixture-only protected
backend described here; this is not activation or recovery guidance. See
[the storage decision](/decisions/terraform-state-envelope-storage.md).

## Authority and identity

The HTTP locator finds the immutable organisation, environment, project and binding UUIDs. The attested class and approved key map determine keys, not the locator or a caller label. An unknown identity fails closed. With the feature off, unprotected bindings keep their legacy backend and a registered protected binding stays held.

A Forest-owned `StateGate` in persistence is the authority for writer mode, epoch, head, lock owner and lock generation. One SQLx transaction acquires the live grant or assignment (`FOR SHARE`), then the target `execution_gate` (`FOR SHARE`), then the C1 child gate. Mutations take the child gate `FOR UPDATE`; reads take it `FOR SHARE`. Revocation and expiry take conflicting authority locks in the same order, not locks on every affected state scope. The `execution_gate` slot is reserved on `main`; the mire-next port checks the live execution tuple there before protected jobs are admitted.

## Publish and read

1. Authorize and reserve a unique staging attempt, recording the observed epoch, lock and expected head. Outside SQL locks, seal the exact input bytes, PUT to the immutable attempt key and verify the exact non-null object version, length and ciphertext SHA-256. A lost PUT reply is resolved against that attempt key.
2. In one gate transaction, recheck the grant or lease against database time and verify epoch, writer configuration, lock, expected head and publishable attempt. Commit the head, history index, attempt outcome, retry receipt and publication fact in the shared outbox. No cloud I/O runs under SQL locks.
3. If the commit reply is lost, check its receipt on a new connection. An exact native retry uses a keyed fingerprint bound to scope, credential and lock generation; it succeeds only while its record is still head. An unknown outcome is not success and does not permit a second append.
4. A read pre-checks authority, then rechecks it in the gate transaction and commits `PlaintextReleaseAuthorized` for the exact reference. Only after an acknowledged commit may the server open that envelope and stream bytes. An ambiguous commit never releases bytes. Record observed completion or abort separately; completion is not proof of client receipt. A missing or mismatched committed object is an integrity failure, never an empty response or a fallback to plaintext.

## Facts and relay

The gate commit is the decision. Mire is the history and audit log, not the authorization database. Version, lock, read, export and grant-use facts are staged in the same SQL transaction and relayed on `project/<project UUID>` with per-scope streams and deterministic IDs derived from outbox rows. The shared relay delivers in gate-sequence order with an exact expected stream version. It halts and alerts on mismatch, alerts on lag, and removes a row only after acknowledgement. History and export read the Mire facts. Events and outbox rows contain metadata, ciphertext hashes and references, never bodies, credentials, raw errors or plaintext digests.

## Collection, migration and restore

Finalization and GC arbitrate on the same gate and staging attempt. A bounded pass claims only provably abandoned attempts after at least seven days and pins the exact version before deletion. It cannot delete pending, committed or retained-referenced versions, even if they are noncurrent. An ambiguous delete leaves that exact attempt tracked.

Each migration import, in original row order under a freeze, commits its index, source-keyed receipt and outbox fact while clearing the marked legacy payload in the same SQL transaction. Mixed lookup keeps the highest visible version. Activation is a separate single-writer decision.

The Mire store, execution and state gates, outbox, and Terraform state and lock tables stay in one Forest Aurora database, with one snapshot and point-in-time recovery timeline. Moving Mire to another database would break that recovery boundary. Recover the exact versioned objects with the database; an older gate with newer Mire facts fails closed.

After any restore or clone, Mire publication stays frozen until an operator verifies that the old writer is excluded and runs `transition_writer`. `StateGate` scopes, like release targets, stay blocked until their history and receipts have been reconciled with the provider. Restoring SQL does not undo cloud applies, notifications or relayed outbox rows. Restore advances the gate epoch and voids prior locks and leases; `archive_v2` carries head and epoch. Reopen only after reconciliation, when the gate head agrees with the last published fact and a refreshed plan has been reviewed. Restore and old-row conversion are not activated by this work.

## Evidence required

Use real PostgreSQL and a versioned local object store for lost PUT and SQL replies, lost read authorization acknowledgement, revocation and stale writer races, corrupt or missing exact versions, ordered relay replay, GC versus finalize and recovery of an older version. Check the real cloud trust boundary and paired backup restore separately before any live scope is enabled.
