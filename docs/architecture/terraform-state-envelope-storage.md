---
type: Architecture
title: Protected Terraform state storage
description: How Forest fences state publication, resolves lost acknowledgements and preserves exact object versions for recovery.
resource: https://github.com/understory-io/forest/blob/main/apps/forest/crates/forest-server/src/destinations/terraformv1.rs
tags: [terraform, state, persistence, recovery]
status: draft
generated: { by: claude-code/openai-codex-gpt-6.2-sol, at: 2026-12-10T14:16:26Z }
---

Status: proposed implementation of [the storage decision](/decisions/terraform-state-envelope-storage.md); local fault coverage and live AWS behavior are not established.

## Authority and identity

The HTTP locator is a compatibility name, not a key identity. Resolve the verified caller and locator to the attested organisation, environment, project and binding UUIDs and the trusted class. Unknown or inconsistent protected identities fail closed. The feature flag enables the protected implementation; it does not select or activate a scope. A persisted protection marker is independent of the flag. All callers of the legacy state store, including non-HTTP readers and lock cleanup, must respect writer ownership rather than fall through because a client is unavailable.

One mire mutation stream per immutable scope holds the head, writer mode and generation, and lock holder and generation. Its snapshots carry current metadata, not history. Inline projections use stream versions and index committed history. The access stream records attempts separately from authorization to release plaintext and any observed completion or abort. Release authorization is durable before bytes leave the server; response completion is not proof of receipt. Events, snapshots and audit omit bodies, raw provider errors, plaintext digests and credentials. Use only bounded, validated lock metadata, not the native request's free-text fields.

The mutation and access-audit streams use the same mire partition key: the C1
scope digest. Mire 0.7 does not route by partition yet. Reservation,
abandonment, collection and publication are events; the publication event
carries the keyed retry receipt. Staging status, the head, history and lookup
receipts are version-guarded projections, not independent SQL decisions. This
keeps the authoritative write within one partition when mire 1.0 replaces
caller-owned transactions. Publication and plaintext release still require a
live authorization fence; the audit stream does not grant access.

## Publish and read

1. Authorize and reserve a unique attempt and object ID in PostgreSQL. Fence the attempt with the observed lock owner and generation, live lease where applicable, expected head and writer/key configuration generation.
2. With no SQL locks held, seal the exact bytes with the shared envelope codec. Write to an immutable attempt key. If a PUT acknowledgement is ambiguous, inspect that exact attempt key, not another attempt or a shared latest key. Verify its non-null version ID and read the exact version back for length and SHA-256 comparison before finalizing.
3. In one mire `TransactionScope`, recheck authorization, lease, lock, expected head, writer and key generation, and confirm the attempt is still publishable. Save the event, version-guarded head and history, terminal attempt status and receipt in this transaction. No S3 or key calls run under SQL locks.
4. After a lost commit acknowledgement, query the receipt on a new connection. Native retries use a secret-keyed fingerprint bound to the credential, scope, lock generation and exact request bytes. A confirmed receipt replays only while its version is still head; a superseded receipt is a conflict. An unresolved outcome is not success and does not permit a second append. An uncertain state write after provider changes is reconciled before another apply.

`BlobRef` carries `opaque_object_id`, `version_id`, `ciphertext_sha256` and `ciphertext_bytes`. Derive the bucket and key from trusted class/scope and object ID; never use a bearer URL. GET and historical lookup fetch the recorded version, verify size and digest, and authenticate the envelope against the expected identity before releasing any bytes. A missing or mismatched committed object is an integrity failure (5xx), not empty state, a latest-version read or a legacy fallback.

## Retention and migration boundary

Finalization and garbage collection compete for the same attempt. An abandonment event excludes a later publication; a committed attempt cannot be abandoned. GC can claim only an irrevocably non-publishable attempt after a minimum seven-day grace. Claims are bounded, skip locked rows, and commit before object I/O. Only exact, provably abandoned staging versions that never committed are eligible in Wave 1. Pending attempts and versions reachable from histories, backups, manifests or holds are not eligible. Ambiguous ownership or delete outcome leaves the attempt tracked. Noncurrent is not a synonym for orphan. Restore names the exact historical object version regardless of which version S3 currently returns for its key.

The migration service will import in original row order under a freeze and use the same staged publication path. Each imported record keeps source ID and time and appends `StateVersionImported`; its index, source-keyed receipt and explicitly marked legacy payload clear share a transaction. Mixed lookup keeps the highest visible version and uses the committed blob for any imported version. Activation is a separate single-writer decision; this storage design neither converts rows nor enables appends during import.

## Evidence required

Against real PostgreSQL and a versioned local S3-compatible store: race concurrent POSTs and GC against finalization; advance the lease, lock and head across a stalled attempt; lose S3 and database acknowledgements; fail before and after PUT, verification and commit; read an older exact version after a newer object version appears; reject a missing committed object; and prove legacy behavior is unchanged with no protected configuration. Before live rollout, verify paired database/object recovery and cloud role, key, version-retention and audit controls separately.
